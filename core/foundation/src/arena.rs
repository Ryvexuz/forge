//! Contiguous typed-ID arena (`Arena<T>`, `ArenaId<T>`).

use core::marker::PhantomData;

pub struct ArenaId<T> {
    index: u32,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Clone for ArenaId<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for ArenaId<T> {}

impl<T> PartialEq for ArenaId<T> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
    }
}

impl<T> Eq for ArenaId<T> {}

impl<T> core::hash::Hash for ArenaId<T> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.index.hash(state);
    }
}

impl<T> core::fmt::Debug for ArenaId<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "ArenaId({})", self.index)
    }
}

impl<T> ArenaId<T> {
    #[inline]
    pub fn index(self) -> usize {
        self.index as usize
    }
}

pub struct Arena<T> {
    items: Vec<T>,
}

impl<T> Default for Arena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Arena<T> {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            items: Vec::with_capacity(cap),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn alloc(&mut self, value: T) -> ArenaId<T> {
        let index = u32::try_from(self.items.len()).expect("arena capacity overflow");
        self.items.push(value);
        ArenaId {
            index,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn get(&self, id: ArenaId<T>) -> Option<&T> {
        self.items.get(id.index as usize)
    }

    #[inline]
    pub fn get_mut(&mut self, id: ArenaId<T>) -> Option<&mut T> {
        self.items.get_mut(id.index as usize)
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (ArenaId<T>, &T)> {
        self.items.iter().enumerate().map(|(i, v)| {
            (
                ArenaId {
                    index: i as u32,
                    _marker: PhantomData,
                },
                v,
            )
        })
    }
}
