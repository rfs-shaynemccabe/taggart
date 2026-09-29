//! A running producer as the engine reaches it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use taggart_engine::{Delivery, Producer, ProducerOutput, RefreshContract};
use taggart_model::io::RevPoint as ModelRevPoint;
use taggart_model::Claim;
use taggart_source_sdk::{RefreshInput, VocabularyEntry};

use crate::exec::{Output, SourceRunner, WireContract, WireDelivery};

/// Claim text a source reported, parsed natively.
pub fn parse_claims(source: &str, text: &str) -> Result<Vec<Claim>, String> {
    taggart_syntax::parse_claims(text)
        .map(|cs| cs.into_iter().map(|p| p.claim).collect())
        .map_err(|e| format!("{source} reported claim text that does not parse: {e}"))
}

/// A delivery on the wire: the claim as canonical text.
pub fn wire(d: &Delivery) -> WireDelivery {
    WireDelivery {
        producer: d.producer.clone(),
        seq: d.seq,
        id: d.id.as_str().to_string(),
        claim: taggart_syntax::print::claim(&d.claim),
        source: d.source.clone(),
        retract: d.retract,
    }
}

/// A refresh contract on the wire.
pub fn wire_contract(c: &RefreshContract) -> WireContract {
    WireContract {
        producer: c.producer.clone(),
        node: c.node.clone(),
        head: c.head.clone(),
        recipe: c.recipe.clone(),
        mode: c.mode.clone(),
        spec: c.spec.clone(),
        output: c.output.clone(),
        schema: c.schema.clone(),
        prompt: c.prompt.clone(),
        basis: c.basis.clone(),
        inputs: c
            .inputs
            .iter()
            .map(|i| RefreshInput { node: i.node.clone(), rev: i.rev.clone(), content: i.content.clone(), truncated: i.truncated })
            .collect(),
        input_cap: c.input_cap,
        vocabulary: c
            .vocabulary
            .iter()
            .map(|v| VocabularyEntry {
                relation: v.relation.clone(),
                gloss: v.gloss.clone(),
                domain: v.domain.clone(),
                range: v.range.clone(),
                modalities: v.modalities.clone(),
            })
            .collect(),
        known: c.known.clone(),
    }
}

/// What a source reported, as the engine takes it: parsed claims and the
/// revisions it wrote.
pub fn output(source: &str, out: Output) -> Result<ProducerOutput, String> {
    let claims = parse_claims(source, &out.claims)?;
    let revisions = out
        .revisions
        .into_iter()
        .map(|p| taggart_engine::Produced {
            node: p.node,
            rev: p.rev,
            parents: p.parents,
            content: p.content,
            inputs: p.inputs.into_iter().map(|i| ModelRevPoint::new(i.node, i.rev)).collect(),
        })
        .collect();
    Ok(ProducerOutput { claims, revisions })
}

/// Starts another runner of the same artifact, for a pool.
pub type StartRunner = Box<dyn FnMut() -> Result<Box<dyn SourceRunner>, String> + Send>;

/// [`Producer`] over a pool of [`SourceRunner`]s of one artifact: it sends
/// each delivery and each `became stale` event, and parses what comes back.
/// Deliveries go to the first runner, in order. A partition of refreshes is
/// spread over up to `concurrency` runners, started as needed and kept for
/// the next partition.
pub struct RunnerProducer {
    pub name: String,
    runners: Vec<Box<dyn SourceRunner>>,
    start: Option<StartRunner>,
    concurrency: usize,
}

impl RunnerProducer {
    pub fn new(name: &str, runner: Box<dyn SourceRunner>) -> RunnerProducer {
        RunnerProducer { name: name.to_string(), runners: vec![runner], start: None, concurrency: 1 }
    }

    /// Runs up to `concurrency` refreshes at once, starting runners with
    /// `start` as a partition needs them.
    pub fn pooled(mut self, concurrency: usize, start: StartRunner) -> RunnerProducer {
        self.concurrency = concurrency.max(1);
        self.start = Some(start);
        self
    }

    /// Up to `want` runners, as many as start.
    fn grow(&mut self, want: usize) {
        while self.runners.len() < want {
            let Some(start) = self.start.as_mut() else { return };
            match start() {
                Ok(r) => self.runners.push(r),
                Err(_) => return,
            }
        }
    }
}

impl Producer for RunnerProducer {
    fn deliver(&mut self, delivery: &Delivery) -> Result<ProducerOutput, String> {
        let out = self.runners[0].deliver(&wire(delivery))?;
        output(&self.name, out)
    }

    fn stale(&mut self, contract: &RefreshContract) -> Result<ProducerOutput, String> {
        let out = self.runners[0].stale(&wire_contract(contract))?;
        output(&self.name, out)
    }

    fn concurrency(&self) -> usize {
        self.concurrency
    }

    fn stale_batch(&mut self, contracts: &[RefreshContract], done: &mut dyn FnMut(usize, Result<ProducerOutput, String>)) {
        self.grow(self.concurrency.min(contracts.len()));
        let workers = self.runners.len().min(contracts.len());
        if workers <= 1 {
            for (i, c) in contracts.iter().enumerate() {
                done(i, self.stale(c));
            }
            return;
        }
        let next = AtomicUsize::new(0);
        let (tx, rx) = mpsc::channel();
        let name = self.name.as_str();
        std::thread::scope(|s| {
            for runner in self.runners.iter_mut().take(workers) {
                let (tx, next) = (tx.clone(), &next);
                s.spawn(move || loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(c) = contracts.get(i) else { break };
                    let result = runner.stale(&wire_contract(c)).and_then(|out| output(name, out));
                    if tx.send((i, result)).is_err() {
                        break;
                    }
                });
            }
            drop(tx);
            // Results arrive as they finish; they are handed on in order.
            let mut arrived = BTreeMap::new();
            let mut due = 0;
            for (i, result) in rx {
                arrived.insert(i, result);
                while let Some(result) = arrived.remove(&due) {
                    done(due, result);
                    due += 1;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use taggart_source_sdk::Produced;

    use super::*;
    use crate::exec::Revision;

    /// Answers a refresh of `n<i>` after `delays[i]`, writing a revision
    /// of the node it was asked for; counts how many calls overlap.
    struct Slow {
        delays: Vec<u64>,
        running: Arc<Mutex<(usize, usize)>>,
    }

    impl SourceRunner for Slow {
        fn extract(&mut self, _: &Revision) -> Result<Output, String> {
            Err("not an extractor".into())
        }

        fn deliver(&mut self, _: &WireDelivery) -> Result<Output, String> {
            Ok(Output::default())
        }

        fn stale(&mut self, c: &WireContract) -> Result<Output, String> {
            {
                let mut r = self.running.lock().unwrap();
                r.0 += 1;
                r.1 = r.1.max(r.0);
            }
            let i: usize = c.node.trim_start_matches('n').parse().unwrap();
            std::thread::sleep(Duration::from_millis(self.delays[i]));
            self.running.lock().unwrap().0 -= 1;
            if i == 2 {
                return Err("the model is down".into());
            }
            let rev = Produced { node: c.node.clone(), rev: "p1".into(), parents: Vec::new(), content: Vec::new(), inputs: Vec::new() };
            Ok(Output { claims: String::new(), revisions: vec![rev] })
        }

        fn running(&self) -> bool {
            true
        }

        fn kind(&self) -> &'static str {
            "process"
        }
    }

    #[test]
    fn a_partition_runs_at_once_and_is_handed_on_in_order() {
        let delays = vec![120, 10, 60, 10, 30];
        let running = Arc::new(Mutex::new((0, 0)));
        let started = Arc::new(Mutex::new(1));
        let slow = |delays: &Vec<u64>, running: &Arc<Mutex<(usize, usize)>>| Slow { delays: delays.clone(), running: running.clone() };
        let (d, r, s) = (delays.clone(), running.clone(), started.clone());
        let start: StartRunner = Box::new(move || {
            *s.lock().unwrap() += 1;
            Ok(Box::new(slow(&d, &r)) as Box<dyn SourceRunner>)
        });
        let mut p = RunnerProducer::new("producer:slow", Box::new(slow(&delays, &running))).pooled(3, start);
        let contracts: Vec<RefreshContract> =
            (0..delays.len()).map(|i| RefreshContract { node: format!("n{i}"), ..RefreshContract::default() }).collect();

        let mut handed = Vec::new();
        p.stale_batch(&contracts, &mut |i, result| {
            let node = result.map(|o| o.revisions[0].node.clone()).unwrap_or_else(|e| e);
            handed.push((i, node));
        });
        let expected: Vec<(usize, String)> =
            (0..5).map(|i| (i, if i == 2 { "the model is down".to_string() } else { format!("n{i}") })).collect();
        assert_eq!(handed, expected, "in the order given, whatever order they finished in");
        assert_eq!(running.lock().unwrap().1, 3, "three at once");
        assert_eq!(*started.lock().unwrap(), 3, "two more runners were started");

        p.stale_batch(&contracts[..2], &mut |_, _| {});
        assert_eq!(*started.lock().unwrap(), 3, "the pool is kept for the next partition");
    }
}
