//! Engine tables: rows in fixed chunks, each charged to the graph class.

use std::{
    io,
    marker::PhantomData,
    ops::{Index, IndexMut},
};

use crate::{model::Id, sys::rt};

const CHUNK: usize = 1024;

/// A table of `T` rows indexed by [`Id<I>`]. Growth never copies a row, and a table never holds twice its size.
pub(super) struct Table<I, T> {
    chunks: Vec<Vec<T, rt::Charge>>,
    len: usize,
    tag: PhantomData<fn() -> I>,
}

impl<I, T> Default for Table<I, T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
            tag: PhantomData,
        }
    }
}

impl<I, T> Table<I, T> {
    pub(super) const fn len(&self) -> usize {
        self.len
    }

    /// Makes room for one more row. A full table takes a new chunk from `graph`.
    pub(super) fn room(&mut self, graph: &rt::Budget) -> io::Result<()> {
        if self.chunks.len() * CHUNK == self.len {
            self.chunks.push(graph.vec(CHUNK)?);
        }
        Ok(())
    }

    /// Appends `row` in the room that [`Table::room`] made.
    pub(super) fn push(&mut self, row: T) -> Id<I> {
        let id = Id::from_index(self.len).expect("a table holds at most u32::MAX rows");
        let chunk = self.chunks.last_mut().filter(|chunk| chunk.len() < CHUNK);
        chunk.expect("`room` comes before `push`").push(row);
        self.len += 1;
        id
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &T> {
        self.chunks.iter().flatten()
    }

    pub(super) fn iter_enumerated(&self) -> impl Iterator<Item = (Id<I>, &T)> {
        Id::range(self.len).zip(self.iter())
    }
}

impl<I, T> Index<Id<I>> for Table<I, T> {
    type Output = T;

    fn index(&self, id: Id<I>) -> &T {
        &self.chunks[id.index() / CHUNK][id.index() % CHUNK]
    }
}

impl<I, T> IndexMut<Id<I>> for Table<I, T> {
    fn index_mut(&mut self, id: Id<I>) -> &mut T {
        &mut self.chunks[id.index() / CHUNK][id.index() % CHUNK]
    }
}
