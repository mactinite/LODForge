//! A map whose values are computed once per key, for caches shared between worker threads
//! (parsed meshes, decoded textures): the first caller of a key computes its value outside the
//! map's lock, callers of the same key wait for it, callers of other keys are not held up.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, OnceLock};

pub struct OnceMap<K, V> {
    slots: Mutex<HashMap<K, Arc<OnceLock<V>>>>,
}

impl<K, V> Default for OnceMap<K, V> {
    fn default() -> Self {
        OnceMap { slots: Mutex::new(HashMap::new()) }
    }
}

impl<K: Eq + Hash, V: Clone> OnceMap<K, V> {
    pub fn new() -> Self {
        Self::default()
    }

    /// The value of `key`, computed by `init` if no caller asked for the key before. `init`
    /// runs at most once per key, without the map locked.
    pub fn get_or_init<Q>(&self, key: &Q, init: impl FnOnce() -> V) -> V
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ToOwned<Owned = K> + ?Sized,
    {
        let slot = {
            let mut slots = self.slots.lock().unwrap();
            match slots.get(key) {
                Some(s) => s.clone(),
                None => slots.entry(key.to_owned()).or_default().clone(),
            }
        };
        slot.get_or_init(init).clone()
    }

    /// How many computed values satisfy `pred`.
    pub fn count(&self, pred: impl Fn(&V) -> bool) -> usize {
        self.slots.lock().unwrap().values().filter(|s| s.get().is_some_and(&pred)).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn computes_once_per_key() {
        let map: OnceMap<String, Option<usize>> = OnceMap::new();
        let calls = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for k in ["a", "bb", "ccc", ""] {
                        let v = map.get_or_init(k, || {
                            calls.fetch_add(1, Ordering::Relaxed);
                            (!k.is_empty()).then_some(k.len())
                        });
                        assert_eq!(v, (!k.is_empty()).then_some(k.len()));
                    }
                });
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        assert_eq!(map.count(|v| v.is_some()), 3);
        assert_eq!(map.count(|v| v.is_none()), 1);
    }
}
