use foundation::arena::Arena;

#[test]
fn arena_alloc_get_mut_and_clear() {
    let mut arena = Arena::new();
    let a = arena.alloc("alpha".to_string());
    let b = arena.alloc("beta".to_string());
    assert_eq!(arena.len(), 2);
    assert_eq!(arena.get(a).map(|s| s.as_str()), Some("alpha"));
    arena.get_mut(b).unwrap().push_str("-2");
    assert_eq!(arena.get(b).map(|s| s.as_str()), Some("beta-2"));

    let collected: Vec<_> = arena.iter().map(|(id, s)| (id.index(), s.as_str())).collect();
    assert_eq!(collected, vec![(0, "alpha"), (1, "beta-2")]);

    arena.clear();
    assert!(arena.is_empty());
    assert_eq!(arena.get(a), None);
}
