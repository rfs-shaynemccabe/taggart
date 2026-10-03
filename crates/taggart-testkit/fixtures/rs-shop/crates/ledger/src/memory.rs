use crate::{Entry, Ledger};

pub struct MemoryLedger {
    pub last: Option<Entry>,
}

impl Ledger for MemoryLedger {
    fn record(&mut self, amount: u64) {
        self.last = Some(Entry { amount });
    }
}
