//! Reading for lists: what a list shows about its rows comes with one query for all of them, not
//! with one per row.
//!
//! The functions that read something of one order, article or print stay the only ones. Inside
//! [`Db::many`] the first call reads it for the whole list, the others take their part of that.
//! It ends with the first write, so nothing outdated can get into the database.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::db::{Db, DbResult};
use crate::orders::Order;
use crate::sql::{params, Row};

/// The ids of a list in a query, its only parameter is [`id_list`].
pub(crate) const IN_LIST: &str = "IN (SELECT value FROM json_each(?1))";

/// What the ids of a list stand for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Of {
    Order,
    Product,
    Job,
    DryerRun,
}

struct Scope {
    /// Tests have several databases on one thread.
    db: usize,
    lists: Vec<(Of, HashSet<i64>, String)>,
    /// Name of the function → `HashMap<i64, Vec<T>>`
    rows: HashMap<&'static str, Box<dyn Any>>,
    /// Name of the function and its argument → `T`
    single: HashMap<(&'static str, String), Box<dyn Any>>,
}

thread_local! {
    static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

/// Something is written: what was read before may be outdated.
pub(crate) fn end() {
    SCOPE.with_borrow_mut(|s| {
        if s.is_some() {
            *s = None;
        }
    });
}

/// The parameter for [`IN_LIST`].
pub(crate) fn id_list(ids: impl IntoIterator<Item = i64>) -> String {
    let ids: Vec<String> = ids.into_iter().map(|i| i.to_string()).collect();
    format!("[{}]", ids.join(","))
}

/// Puts the scope around it back, also after a panic.
struct Restore(Option<Scope>);

impl Drop for Restore {
    fn drop(&mut self) {
        SCOPE.set(self.0.take());
    }
}

impl Db {
    fn scope_key(&self) -> usize {
        self as *const Self as usize
    }

    /// Runs `f`, which reads something about each of these orders, articles or prints.
    pub fn many<R>(&self, lists: &[(Of, &[i64])], f: impl FnOnce() -> R) -> R {
        let lists = lists.iter().map(|(of, ids)| (*of, ids.iter().copied().collect(), id_list(ids.iter().copied()))).collect();
        let scope = Scope { db: self.scope_key(), lists, rows: HashMap::new(), single: HashMap::new() };
        let _outer = Restore(SCOPE.replace(Some(scope)));
        f()
    }

    /// `f` for each of these orders, what it reads about them comes in one go.
    pub fn each_order<T>(&self, orders: &[Order], f: impl FnMut(&Order) -> DbResult<T>) -> DbResult<Vec<T>> {
        let ids: Vec<i64> = orders.iter().map(|o| o.id).collect();
        self.many(&[(Of::Order, &ids)], || orders.iter().map(f).collect())
    }

    /// The rows of one order (article, print). `load` gets a list of ids and answers with the rows
    /// of all of them, each with the id it belongs to.
    pub(crate) fn rows_of<T: Clone + 'static>(&self, of: Of, name: &'static str, id: i64, load: impl FnOnce(&str) -> DbResult<Vec<(i64, T)>>) -> DbResult<Vec<T>> {
        enum Known<T> {
            Rows(Vec<T>),
            List(String),
        }
        let known = SCOPE.with_borrow(|s| {
            let s = s.as_ref().filter(|s| s.db == self.scope_key())?;
            let (_, _, list) = s.lists.iter().find(|(o, ids, _)| *o == of && ids.contains(&id))?;
            Some(match s.rows.get(name).and_then(|m| m.downcast_ref::<HashMap<i64, Vec<T>>>()) {
                Some(all) => Known::Rows(all.get(&id).cloned().unwrap_or_default()),
                None => Known::List(list.clone()),
            })
        });
        match known {
            Some(Known::Rows(v)) => Ok(v),
            Some(Known::List(list)) => {
                let mut all: HashMap<i64, Vec<T>> = HashMap::new();
                for (id, row) in load(&list)? {
                    all.entry(id).or_default().push(row);
                }
                let mine = all.get(&id).cloned().unwrap_or_default();
                SCOPE.with_borrow_mut(|s| {
                    if let Some(s) = s.as_mut().filter(|s| s.db == self.scope_key()) {
                        s.rows.insert(name, Box::new(all));
                    }
                });
                Ok(mine)
            }
            None => Ok(load(&id_list([id]))?.into_iter().map(|(_, row)| row).collect()),
        }
    }

    /// `rows_of` with a query. Its last column is the id a row belongs to, [`IN_LIST`] picks the ids.
    pub(crate) fn select_of<T: Clone + 'static>(&self, of: Of, name: &'static str, id: i64, sql: &str, row: impl Fn(&Row) -> crate::sql::Result<T>) -> DbResult<Vec<T>> {
        self.rows_of(of, name, id, |list| {
            let rows = self.c().query_all(sql, params![list]).map_err(|e| e.to_string())?;
            rows.iter().map(|r| Ok((r.last_id()?, row(r)?))).collect::<crate::sql::Result<_>>().map_err(|e| e.to_string())
        })
    }

    /// Something the rows of a list have in common (a setting, a printer): read once for the list.
    pub(crate) fn once<T: Clone + 'static, E>(&self, name: &'static str, key: &str, load: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let at = (name, key.to_string());
        let known = SCOPE.with_borrow(|s| {
            let s = s.as_ref().filter(|s| s.db == self.scope_key())?;
            Some(s.single.get(&at).and_then(|v| v.downcast_ref::<T>()).cloned())
        });
        match known {
            None => load(),
            Some(Some(v)) => Ok(v),
            Some(None) => {
                let v = load()?;
                SCOPE.with_borrow_mut(|s| {
                    if let Some(s) = s.as_mut().filter(|s| s.db == self.scope_key()) {
                        s.single.insert(at, Box::new(v.clone()));
                    }
                });
                Ok(v)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::{ItemInput, OrderInput};

    #[test]
    fn a_list_reads_once() {
        let db = Db::open_memory();
        let ids: Vec<i64> = (0..3)
            .map(|n| {
                let id = db.create_order(&OrderInput { title: format!("A{n}"), ..Default::default() }).unwrap();
                for k in 0..n {
                    db.add_item(id, &ItemInput { description: format!("P{k}"), unit_price: 2.0, ..Default::default() }).unwrap();
                }
                id
            })
            .collect();
        let asked = std::cell::Cell::new(0);
        let count = |id: i64| {
            db.rows_of(Of::Order, "test", id, |list| {
                asked.set(asked.get() + 1);
                let rows = db.c().query_all("SELECT order_id, description FROM order_items WHERE order_id IN (SELECT value FROM json_each(?1)) ORDER BY id", crate::sql::params![list]).unwrap();
                Ok(rows.iter().map(|r| (r.get::<_, i64>(0).unwrap(), r.get::<_, String>(1).unwrap())).collect())
            })
            .unwrap()
        };
        let all = |ids: &[i64]| ids.iter().map(|&id| count(id).len()).collect::<Vec<_>>();
        assert_eq!((all(&ids), asked.replace(0)), (vec![0, 1, 2], 3), "one by one");
        db.many(&[(Of::Order, &ids)], || {
            assert_eq!((all(&ids), asked.replace(0)), (vec![0, 1, 2], 1), "all at once");
            assert_eq!(count(ids[2]), ["P0", "P1"]);
            // others are read as always
            db.many(&[(Of::Order, &ids[..1])], || assert_eq!((all(&ids), asked.replace(0)), (vec![0, 1, 2], 3)));
            // and after a write nothing is taken from before
            let read = |key: &str| db.once("test", key, || { asked.set(asked.get() + 1); Ok::<_, String>(key.len()) }).unwrap();
            assert_eq!((read("ab"), read("ab"), read("abc"), asked.replace(0)), (2, 2, 3, 2));
            db.add_item(ids[0], &ItemInput { description: "neu".into(), unit_price: 1.0, ..Default::default() }).unwrap();
            assert_eq!((all(&ids), read("ab")), (vec![1, 1, 2], 2));
            assert_eq!(asked.replace(0), 4);
        });
        assert_eq!(all(&[]), Vec::<usize>::new());
        db.many(&[(Of::Order, &[])], || assert_eq!(count(ids[2]).len(), 2));
    }
}
