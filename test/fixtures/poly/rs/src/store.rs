pub struct Store;

impl Store {
    pub fn new() -> Store {
        Store
    }

    pub fn put(&self, x: i32) {
        self.log(x);
    }

    fn log(&self, _x: i32) {}
}
