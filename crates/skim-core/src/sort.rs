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

/// A total order: numbers before strings, and NaN after every other number.
pub fn compare_keys(a: &[K], b: &[K]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = match (x, y) {
            (K::S(x), K::S(y)) => js::cmp_utf16(x, y),
            (K::N(x), K::N(y)) => x
                .partial_cmp(y)
                .unwrap_or_else(|| x.is_nan().cmp(&y.is_nan())),
            (K::N(_), K::S(_)) => Ordering::Less,
            (K::S(_), K::N(_)) => Ordering::Greater,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nan_and_mixed_kinds_have_one_order_whatever_the_input_order() {
        let mut items = vec![
            K::from("b"),
            K::N(2.0),
            K::N(f64::NAN),
            K::N(1.0),
            K::from("a"),
            K::N(f64::NAN),
        ];
        for _ in 0..items.len() {
            let sorted = sort_by(items.clone(), |k| vec![k.clone()]);
            assert_eq!(
                format!("{sorted:?}"),
                r#"[N(1.0), N(2.0), N(NaN), N(NaN), S("a"), S("b")]"#
            );
            items.rotate_left(1);
        }
        assert_eq!(
            compare_keys(&[K::N(0.0), K::N(1.0)], &[K::N(-0.0), K::N(1.0)]),
            Ordering::Equal
        );
    }
}
