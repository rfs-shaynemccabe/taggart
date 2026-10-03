pub struct Cart {
    pub items: [u64; 2],
}

impl Cart {
    pub fn total(&self) -> u64 {
        self.items[0] + self.items[1]
    }
}
