//! Stable sort by key arrays (src/sort.ts): elements compare as UTF-16 strings or numbers, then shorter keys first.

use std::cmp::Ordering;

use crate::js;

#[derive(Clone, Debug)]
pub enum K {
    S(String),
    N(f64),
}

impl From<&str> for K {
    fn from(s: &str) -> Self {
        K::S(s.to_string())
    }
}
impl From<String> for K {
    fn from(s: String) -> Self {
        K::S(s)
    }
}
impl From<&String> for K {
    fn from(s: &String) -> Self {
        K::S(s.clone())
    }
}
impl From<i64> for K {
    fn from(n: i64) -> Self {
        K::N(n as f64)
    }
}
impl From<usize> for K {
    fn from(n: usize) -> Self {
        K::N(n as f64)
    }
}
impl From<f64> for K {
    fn from(n: f64) -> Self {
        K::N(n)
    }
}

pub fn compare_keys(a: &[K], b: &[K]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = match (x, y) {
            (K::S(x), K::S(y)) => js::cmp_utf16(x, y),
            (K::N(x), K::N(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
            _ => Ordering::Equal,
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// sortBy(items, key): a stable sort by the key of each item.
pub fn sort_by<T>(items: Vec<T>, key: impl Fn(&T) -> Vec<K>) -> Vec<T> {
    let mut keyed: Vec<(Vec<K>, T)> = items.into_iter().map(|t| (key(&t), t)).collect();
    keyed.sort_by(|a, b| compare_keys(&a.0, &b.0));
    keyed.into_iter().map(|(_, t)| t).collect()
}

/// keys!(a, b, c): a sort key of values convertible to K.
#[macro_export]
macro_rules! keys {
    ($($x:expr),* $(,)?) => {
        vec![$($crate::sort::K::from($x)),*]
    };
}
