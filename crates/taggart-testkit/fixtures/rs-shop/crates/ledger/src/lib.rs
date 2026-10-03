pub mod memory;

pub trait Ledger {
    fn record(&mut self, amount: u64);
}

pub struct Entry {
    pub amount: u64,
}

fn audit(entries: &[Entry]) -> usize {
    entries.len()
}
