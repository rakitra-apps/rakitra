//! The route table in use, swapped whole (ADR 0017).

use std::sync::{Arc, PoisonError, RwLock};

use rakitra_ipc::proxy::RouteTable;

/// The table every request reads, or none before the proxy has one.
///
/// A reader takes the lock only to clone the `Arc`, and a new table is
/// swapped in under the write lock, so a request sees either the old table
/// or the new one, never a mix. The lock is never held across an `.await`.
#[derive(Debug)]
pub(crate) struct Routes {
    current: RwLock<Option<Arc<RouteTable>>>,
}

impl Routes {
    /// Starts with `table`, the one kept on disk if there was one.
    pub(crate) fn new(table: Option<RouteTable>) -> Self {
        Self {
            current: RwLock::new(table.map(Arc::new)),
        }
    }

    /// The table in use now.
    pub(crate) fn current(&self) -> Option<Arc<RouteTable>> {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests the value inside is still a whole table.
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Puts `table` in use.
    pub(crate) fn replace(&self, table: Arc<RouteTable>) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Some(table);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::state::tests::table;

    #[test]
    fn a_reader_keeps_the_table_it_took_while_a_new_one_goes_in() {
        let routes = Routes::new(Some(table(1, &["example.com"])));
        let before = routes.current().unwrap();

        routes.replace(Arc::new(table(2, &["other.example"])));

        assert_eq!(before.revision(), 1);
        assert_eq!(routes.current().unwrap().revision(), 2);
    }

    #[test]
    fn without_a_table_on_disk_there_is_none() {
        assert_eq!(Routes::new(None).current(), None);
    }
}
