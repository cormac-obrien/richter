use bevy_mod_scripting_qcvm::QcString;
use hashbrown::HashMap;
use snafu::Snafu;

/// Maximum permitted length of a precache path.
const MAX_PRECACHE_PATH: usize = 64;

#[derive(Snafu, Debug)]
pub enum PrecacheError {
    #[snafu(display("Tried to precache the null string"))]
    NullString,
    #[snafu(display("precache name (\"{name}\") too long: max length is {MAX_PRECACHE_PATH}"))]
    NameTooLong { name: String },
    #[snafu(display("cannot precache \"{name}\": precache is full ({max} entries)"))]
    Full { name: String, max: usize },
}

/// A list of resources to be loaded before entering the game.
///
/// This is used by the server to inform clients which resources (sounds and
/// models) they should load before joining. It also serves as the canonical
/// mapping of resource IDs for a given level.
///
/// The maximum number of entries comes from the protocol (see `ProtocolLimits`).
#[derive(Debug)]
pub struct Precache {
    items: Vec<QcString>,
    name_to_index: HashMap<QcString, usize>,
    /// The maximum number of entries, not counting index 0.
    max_entries: usize,
}

/// Offset the index in order to allow `0` to represent null.
const OFFSET: usize = 1;

impl Precache {
    /// Creates a new empty `Precache`, which can hold `max_entries` entries (not counting index 0,
    /// which means "none").
    pub fn new(max_entries: usize) -> Precache {
        Precache { items: Vec::new(), name_to_index: HashMap::new(), max_entries }
    }

    /// The maximum number of entries, not counting index 0.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Retrieves an item from the precache if the item exists.
    ///
    /// `index` is 1-based, as returned by [`Precache::find`]: index 0 means "none".
    pub fn get(&self, index: usize) -> QcString {
        index.checked_sub(OFFSET).and_then(|i| self.items.get(i).cloned()).unwrap_or_default()
    }

    /// Returns the index of the target value if it exists.
    pub fn find<S>(&self, target: S) -> Option<usize>
    where
        S: Into<QcString>,
    {
        let target = target.into();
        self.name_to_index.get(&target).copied()
    }

    /// Adds an item to the precache.
    ///
    /// If the item already exists in the precache, this has no effect.
    pub fn precache<S>(&mut self, item: S) -> Result<(), PrecacheError>
    where
        S: Into<QcString>,
    {
        let item = item.into();

        // >= as we need space for NUL
        if item.as_bytes().unwrap_or_default().len() >= MAX_PRECACHE_PATH {
            return Err(PrecacheError::NameTooLong {
                name: item.to_string_lossy().unwrap_or_default().into_owned(),
            });
        }

        match self.name_to_index.entry(item.clone()) {
            hashbrown::hash_map::Entry::Occupied(_) => {}
            hashbrown::hash_map::Entry::Vacant(vacant_entry) => {
                if self.items.len() >= self.max_entries {
                    return Err(PrecacheError::Full {
                        name: item.to_string_lossy().unwrap_or_default().into_owned(),
                        max: self.max_entries,
                    });
                }
                self.items.push(item.clone());
                let new_idx = self.items.len();
                vacant_entry.insert(new_idx);
            }
        }

        Ok(())
    }

    /// Returns an iterator over the values in the precache.
    pub fn iter(&self) -> impl Iterator<Item = QcString> {
        self.items.iter().cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_PRECACHE: usize = u8::MAX as usize;

    #[test]
    fn test_precache_empty() {
        let p = Precache::new(MAX_PRECACHE);
        assert_eq!(QcString::NULL, p.get(0));
        assert_eq!(QcString::NULL, p.get(1));
    }

    #[test]
    fn test_precache_one() {
        let mut p = Precache::new(MAX_PRECACHE);

        p.precache("hello").unwrap();
        assert_eq!(QcString::NULL, p.get(0));
        assert_eq!(QcString::from("hello"), p.get(1));
        assert_eq!(Some(1), p.find("hello"));
        assert_eq!(QcString::NULL, p.get(2));
    }

    #[test]
    fn test_precache_several() {
        let mut p = Precache::new(MAX_PRECACHE);

        let items = &["Quake", "is", "a", "1996", "first-person", "shooter"];

        for &item in items {
            p.precache(item).unwrap();
        }

        // Pick an element in the middle
        assert_eq!(QcString::from("first-person"), p.get(5));
        // The last element is reachable.
        assert_eq!(QcString::from("shooter"), p.get(items.len()));
        assert_eq!(QcString::NULL, p.get(items.len() + 1));

        // `find` and `get` agree on indices.
        for &item in items {
            assert_eq!(QcString::from(item), p.get(p.find(item).unwrap()));
        }

        // Check all the elements
        for (precached, &original) in p.iter().zip(items.iter()) {
            assert_eq!(precached, QcString::from(original));
        }
    }

    #[test]
    fn test_precache_errors() {
        let mut p = Precache::new(MAX_PRECACHE);

        assert!(matches!(
            p.precache(QcString::from("x".repeat(MAX_PRECACHE_PATH + 1).as_str())),
            Err(PrecacheError::NameTooLong { .. })
        ));

        for i in 0..p.max_entries() {
            p.precache(format!("{i}").as_str()).unwrap();
        }
        // Indices must fit in a byte for NetQuake.
        assert_eq!(p.find("254"), Some(MAX_PRECACHE));

        // Even if the precache is full, we should be able to call `precache` for
        // something that's already been precached.
        p.precache("0").unwrap();
        assert!(matches!(p.precache("one-too-many"), Err(PrecacheError::Full { .. })));
    }
}
