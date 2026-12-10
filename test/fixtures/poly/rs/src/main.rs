mod store;
use crate::store::Store;
use std::io;

fn main() {
    let s = Store::new();
    s.put(1);
    io::stdin();
}
