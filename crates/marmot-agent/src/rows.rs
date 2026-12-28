//! What the core keeps across a restart, as rows: each thing kept is one, with a kind, a key and a
//! value, the last two as JSON. The collections here hold what there is of one kind and note which
//! entries they handed out for a change. So a save writes those and looks at no other (#499), and
//! no code has to say what it changed.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};

/// A row of one kind: its key and its value. `None` when there is none, or none any more.
pub(crate) type Row = (String, Option<String>);

/// All there is of one kind.
pub(crate) trait Part {
    /// Takes in a row as it was kept.
    fn read(&mut self, key: &str, value: &str) -> serde_json::Result<()>;
    /// Every row.
    fn rows(&self) -> serde_json::Result<Vec<Row>>;
    /// The rows that may have changed since [`Self::kept`].
    fn changed(&self) -> serde_json::Result<Vec<Row>>;
    /// What changed is on disk now.
    fn kept(&mut self);
}

/// Entries by their keys, each a row, in the order of the keys. What only reads them has the
/// [`BTreeMap`].
#[derive(Clone)]
pub(crate) struct Rows<K, V> {
    entries: BTreeMap<K, V>,
    /// The keys of the entries that were handed out for a change, put in or taken out.
    changed: BTreeSet<K>,
}

impl<K: Ord + Clone, V> Rows<K, V> {
    /// The entry at `key`, to be changed.
    pub(crate) fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let (own, _) = self.entries.get_key_value(key)?;
        self.changed.insert(own.clone());
        self.entries.get_mut(key)
    }

    /// The same, made by `make` if there is none.
    pub(crate) fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        self.changed.insert(key.clone());
        self.entries.entry(key).or_insert_with(make)
    }

    /// Each entry that is as `which` asks, to be changed.
    pub(crate) fn each_mut(
        &mut self,
        which: impl Fn(&V) -> bool,
    ) -> impl DoubleEndedIterator<Item = &mut V> {
        let Self { entries, changed } = self;
        (entries.iter_mut())
            .filter(move |(_, entry)| which(entry))
            .map(|(key, entry)| {
                changed.insert(key.clone());
                entry
            })
    }

    pub(crate) fn insert(&mut self, key: K, entry: V) {
        self.changed.insert(key.clone());
        self.entries.insert(key, entry);
    }

    pub(crate) fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let (key, entry) = self.entries.remove_entry(key)?;
        self.changed.insert(key);
        Some(entry)
    }

    /// Takes out each entry that is not as `keep` asks.
    pub(crate) fn retain(&mut self, keep: impl Fn(&V) -> bool) {
        let Self { entries, changed } = self;
        entries.retain(|key, entry| {
            let keep = keep(entry);
            if !keep {
                changed.insert(key.clone());
            }
            keep
        });
    }

    /// Where the first entry is that is as `which` asks.
    pub(crate) fn position(&self, which: impl Fn(&V) -> bool) -> Option<K> {
        let found = self.entries.iter().find(|(_, entry)| which(entry));
        found.map(|(key, _)| key.clone())
    }

    /// The entries, to change of them only what their rows leave out: it is not noted.
    pub(crate) fn unnoted(&mut self) -> &mut BTreeMap<K, V> {
        &mut self.entries
    }
}

/// A list. Its keys say only what comes before what.
impl<V> Rows<i64, V> {
    pub(crate) fn push_back(&mut self, entry: V) {
        let last = self.entries.last_key_value();
        self.insert(last.map_or(0, |(at, _)| at + 1), entry);
    }

    pub(crate) fn push_front(&mut self, entry: V) {
        let first = self.entries.first_key_value();
        self.insert(first.map_or(0, |(at, _)| at - 1), entry);
    }

    pub(crate) fn pop_front(&mut self) -> Option<V> {
        let (&first, _) = self.entries.first_key_value()?;
        self.remove(&first)
    }
}

impl<K, V> Default for Rows<K, V> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            changed: BTreeSet::new(),
        }
    }
}

/// Entries that no store has yet: each is a change.
impl<K: Ord + Clone, V> From<BTreeMap<K, V>> for Rows<K, V> {
    fn from(entries: BTreeMap<K, V>) -> Self {
        Self {
            changed: entries.keys().cloned().collect(),
            entries,
        }
    }
}

impl<V> FromIterator<V> for Rows<i64, V> {
    fn from_iter<I: IntoIterator<Item = V>>(entries: I) -> Self {
        BTreeMap::from_iter((0..).zip(entries)).into()
    }
}

/// What was changed since a save is no part of what they are.
impl<K: PartialEq, V: PartialEq> PartialEq for Rows<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl<K, V> Deref for Rows<K, V> {
    type Target = BTreeMap<K, V>;

    fn deref(&self) -> &BTreeMap<K, V> {
        &self.entries
    }
}

impl<K, V> Rows<K, V>
where
    K: Ord + Serialize,
    V: Serialize,
{
    /// The row of the entry at `key`. One with nothing in it has none: a chat that only a running
    /// core knows something of is not kept.
    fn row(&self, key: &K) -> serde_json::Result<Row> {
        let entry = self.entries.get(key).map(serde_json::to_string);
        let entry = entry.transpose()?.filter(|entry| entry != "{}");
        Ok((serde_json::to_string(key)?, entry))
    }
}

impl<K, V> Part for Rows<K, V>
where
    K: Ord + Serialize + DeserializeOwned,
    V: Serialize + DeserializeOwned,
{
    fn read(&mut self, key: &str, value: &str) -> serde_json::Result<()> {
        let (key, entry) = (serde_json::from_str(key)?, serde_json::from_str(value)?);
        self.entries.insert(key, entry);
        Ok(())
    }

    fn rows(&self) -> serde_json::Result<Vec<Row>> {
        self.entries.keys().map(|key| self.row(key)).collect()
    }

    fn changed(&self) -> serde_json::Result<Vec<Row>> {
        self.changed.iter().map(|key| self.row(key)).collect()
    }

    fn kept(&mut self) {
        self.changed.clear();
    }
}

/// Single values, the fields of `T`, each a row under its name once it differs from what it is in a
/// new `T`. They are few and small, so a change of one counts as a change of all.
#[derive(Clone, Default)]
pub(crate) struct Fields<T> {
    fields: T,
    changed: bool,
}

impl<T> From<T> for Fields<T> {
    fn from(fields: T) -> Self {
        Self {
            fields,
            changed: true,
        }
    }
}

impl<T: PartialEq> PartialEq for Fields<T> {
    fn eq(&self, other: &Self) -> bool {
        self.fields == other.fields
    }
}

impl<T> Deref for Fields<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.fields
    }
}

impl<T> DerefMut for Fields<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.changed = true;
        &mut self.fields
    }
}

impl<T: Default + Serialize + DeserializeOwned> Part for Fields<T> {
    fn read(&mut self, key: &str, value: &str) -> serde_json::Result<()> {
        let name: String = serde_json::from_str(key)?;
        let mut fields = serde_json::to_value(&self.fields)?;
        fields[name] = serde_json::from_str(value)?;
        self.fields = serde_json::from_value(fields)?;
        Ok(())
    }

    fn rows(&self) -> serde_json::Result<Vec<Row>> {
        let new = serde_json::to_value(T::default())?;
        let Value::Object(fields) = serde_json::to_value(&self.fields)? else {
            unreachable!("the fields of a struct");
        };
        let rows = fields.into_iter().map(|(name, value)| {
            let value = (value != new[&name]).then(|| value.to_string());
            Ok((serde_json::to_string(&name)?, value))
        });
        rows.collect()
    }

    fn changed(&self) -> serde_json::Result<Vec<Row>> {
        if self.changed {
            self.rows()
        } else {
            Ok(Vec::new())
        }
    }

    fn kept(&mut self) {
        self.changed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A change of a list of numbers. The one that is changed or left out is a number in it.
    #[derive(Clone, Debug)]
    enum Change {
        PushBack(u8),
        PushFront(u8),
        PopFront,
        GetMut(i64),
        Remove(i64),
        EachMut(u8),
        Retain(u8),
        Make(i64),
        Save,
    }

    fn change() -> impl Strategy<Value = Change> {
        prop_oneof![
            (0..9u8).prop_map(Change::PushBack),
            (0..9u8).prop_map(Change::PushFront),
            Just(Change::PopFront),
            (-3..6i64).prop_map(Change::GetMut),
            (-3..6i64).prop_map(Change::Remove),
            (0..9u8).prop_map(Change::EachMut),
            (0..9u8).prop_map(Change::Retain),
            (-3..6i64).prop_map(Change::Make),
            Just(Change::Save),
        ]
    }

    proptest! {
        // Whatever is done with a list, the rows it says have changed, put in the place of those
        // saved before, are all that it has. Catches a way to change an entry that is not noted: a
        // save would leave it as it was, and a restart would bring it back.
        #[test]
        fn what_is_noted_is_all_that_changed(changes in prop::collection::vec(change(), 0..40)) {
            let mut list = Rows::<i64, u8>::default();
            let mut on_disk = BTreeMap::new();
            for change in changes.into_iter().chain([Change::Save]) {
                match change {
                    Change::PushBack(n) => list.push_back(n),
                    Change::PushFront(n) => list.push_front(n),
                    Change::PopFront => drop(list.pop_front()),
                    Change::GetMut(at) => {
                        if let Some(n) = list.get_mut(&at) {
                            *n += 1;
                        }
                    }
                    Change::Remove(at) => drop(list.remove(&at)),
                    Change::EachMut(which) => list.each_mut(|n| *n == which).for_each(|n| *n += 1),
                    Change::Retain(which) => list.retain(|n| *n != which),
                    Change::Make(at) => *list.get_or_insert_with(at, || 0) += 1,
                    Change::Save => {
                        for (key, value) in list.changed().unwrap() {
                            match value {
                                Some(value) => on_disk.insert(key, value),
                                None => on_disk.remove(&key),
                            };
                        }
                        list.kept();
                        prop_assert!(list.changed().unwrap().is_empty());
                        let all = list.rows().unwrap().into_iter();
                        let all = all.map(|(key, value)| (key, value.unwrap()));
                        prop_assert_eq!(&on_disk, &all.collect());
                        let mut read = Rows::default();
                        for (key, value) in &on_disk {
                            read.read(key, value).unwrap();
                        }
                        prop_assert!(read == list && read.changed().unwrap().is_empty());
                    }
                }
            }
        }
    }
}
