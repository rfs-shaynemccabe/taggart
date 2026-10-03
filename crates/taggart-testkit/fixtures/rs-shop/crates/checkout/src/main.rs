mod cart;

use shop_ledger::memory::MemoryLedger;
use shop_ledger::Ledger;

fn main() {
    let mut ledger = MemoryLedger { last: None };
    let cart = cart::Cart { items: [3, 4] };
    ledger.record(cart.total());
}
