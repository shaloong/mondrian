use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::de::{Deserializer, Error, MapAccess, Visitor};

use super::{IdSelector, PlaneError};

const MAX_ENTRIES: usize = 65536;
const MAX_NAME_BYTES: usize = 1024;

pub(super) fn hex(digits: &str) -> Option<u32> {
    (digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(digits, 16).ok())
        .flatten()
}

// The file representation reserves exponents 0 and 255. Alter the low bit
// of just those exponents. This is *not* a numeric cast of the hash.
fn encoded(hash: u32) -> u32 {
    match (hash >> 23) & 0xff {
        0 | 255 => hash ^ (1 << 23),
        _ => hash,
    }
}

struct Manifest;

impl<'de> Visitor<'de> for Manifest {
    type Value = BTreeMap<String, u32>;

    fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.write_str("an object of unique names and eight-digit hexadecimal IDs")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = BTreeMap::new();
        let mut unique = BTreeSet::new();
        while let Some(name) = map.next_key::<String>()? {
            if entries.len() >= MAX_ENTRIES
                || !(1..=MAX_NAME_BYTES).contains(&name.len())
                || name.contains('\0')
            {
                return Err(A::Error::custom("ID manifest size or name"));
            }
            let value = map.next_value::<String>()?;
            let hash = hex(&value).ok_or_else(|| A::Error::custom("ID hash"))?;
            if !unique.insert(encoded(hash)) || entries.insert(name, hash).is_some() {
                return Err(A::Error::custom("ambiguous ID manifest"));
            }
        }
        Ok(entries)
    }
}

pub(super) fn resolve(
    manifest: Option<&[u8]>,
    selectors: &[IdSelector<'_>],
) -> Result<Vec<u32>, PlaneError> {
    let mut names = BTreeMap::new();
    if let Some(bytes) = manifest {
        let mut input = serde_json::Deserializer::from_slice(bytes);
        names = input
            .deserialize_map(Manifest)
            .and_then(|map| input.end().map(|()| map))
            .map_err(|_| PlaneError::Invalid("ID manifest"))?;
    }
    let mut matched = BTreeMap::new();
    for &selector in selectors {
        let hash = match selector {
            IdSelector::Name(name) => *names.get(name).ok_or(PlaneError::Selection)?,
            IdSelector::Hash(raw) => raw,
        };
        if matched.insert(encoded(hash), hash).is_some_and(|prior| prior != hash) {
            return Err(PlaneError::Invalid("ambiguous selected ID"));
        }
    }
    for &raw in names.values() {
        if matched.get(&encoded(raw)).is_some_and(|&selected| selected != raw) {
            return Err(PlaneError::Invalid("ambiguous selected ID"));
        }
    }
    Ok(matched.into_keys().collect())
}
