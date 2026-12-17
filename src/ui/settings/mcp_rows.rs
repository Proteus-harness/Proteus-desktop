//! A profile row is not its editable name or its current list position.

use proteus_contracts::domain::ConfiguredMcpServerConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Id(u64);

impl Id {
    pub(super) fn key(self) -> String {
        format!("mcp-profile:{}", self.0)
    }

    pub(super) fn advanced(self) -> String {
        format!("mcp-profile:{}:advanced", self.0)
    }

    pub(super) fn field(self, field: &str) -> String {
        format!("mcp-profile:{}:field:{field}", self.0)
    }
}

#[derive(Default)]
pub(super) struct Rows {
    next: u64,
    ids: Vec<Id>,
}

impl Rows {
    pub(super) fn at(&self, index: usize) -> Id {
        self.ids[index]
    }

    pub(super) fn index(&self, id: Id) -> Option<usize> {
        self.ids.iter().position(|item| *item == id)
    }

    fn issue(&mut self) -> Id {
        let id = Id(self.next);
        self.next += 1;
        id
    }

    pub(super) fn push(&mut self) -> Id {
        let id = self.issue();
        self.ids.push(id);
        id
    }

    pub(super) fn remove(&mut self, index: usize) {
        self.ids.remove(index);
    }

    /// Exact rows keep their raw buffers. If accepted values changed, the
    /// same name can keep its disclosure, but must get fresh editors.
    pub(super) fn reconcile(
        &mut self,
        before: &[ConfiguredMcpServerConfig],
        after: &[ConfiguredMcpServerConfig],
        mut changed: impl FnMut(Id, bool),
    ) {
        let mut ids = vec![None; after.len()];
        let mut exact = vec![false; before.len()];
        for (index, (server, &id)) in before.iter().zip(&self.ids).enumerate() {
            if let Some(dest) = after
                .iter()
                .enumerate()
                .position(|(dest, entry)| ids[dest].is_none() && entry == server)
            {
                ids[dest] = Some(id);
                exact[index] = true;
            }
        }
        for ((server, &id), exact) in before.iter().zip(&self.ids).zip(exact) {
            if exact {
                continue;
            }
            let dest = after
                .iter()
                .enumerate()
                .position(|(dest, entry)| ids[dest].is_none() && entry.name == server.name);
            if let Some(dest) = dest {
                ids[dest] = Some(id);
            }
            changed(id, dest.is_some());
        }
        self.ids = ids
            .into_iter()
            .map(|id| id.unwrap_or_else(|| self.issue()))
            .collect();
    }
}
