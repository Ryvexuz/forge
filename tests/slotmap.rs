use foundation::slotmap::SlotMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct DropCounter(Arc<AtomicUsize>);
impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn slotmap_generational_keys_and_no_leaks() {
    let drops = Arc::new(AtomicUsize::new(0));
    {
        let mut map = SlotMap::new();
        let k1 = map.insert((10, DropCounter(drops.clone())));
        let k2 = map.insert((20, DropCounter(drops.clone())));
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(k1).unwrap().0, 10);

        let removed = map.remove(k1).unwrap();
        assert_eq!(removed.0, 10);
        drop(removed);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(!map.contains(k1));
        assert!(map.get(k1).is_none());

        // Reusing slot bumps generation so stale k1 still fails.
        let k3 = map.insert((30, DropCounter(drops.clone())));
        assert_eq!(k3.index(), k1.index());
        assert_ne!(k3.generation(), k1.generation());
        assert!(map.get(k1).is_none());
        assert_eq!(map.get(k3).unwrap().0, 30);
        assert_eq!(map.get(k2).unwrap().0, 20);
        assert_eq!(map.len(), 2);
    }
    assert_eq!(drops.load(Ordering::Relaxed), 3);
}
