//! Read-only attachment for static values and immutable Bytes curves.

use super::*;
use curves::{BytesCurveIdentity, HeldBytesQuery, QueryContext};
use mondrian_core::{ParameterBytes, TimelineTime, MAX_PARAMETER_BYTES};
use mondrian_effects::effect::EffectBinaryCurve;
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// Descriptors, installed values and the complete staged replacement can
/// coexist. Each set is limited to one aggregate snapshot.
pub(super) const NATIVE_PEAK_BYTES: usize = 3 * MAX_PARAMETER_BYTES;
const BLOCK: usize = 1024 * 1024;
// Includes one key's time, slice owner and allocator overhead, plus a
// full query context, map entry, allocation overhead and name per curve.
const CURVE_KEY_STORAGE: usize = 64;
const CURVE_STORAGE: usize = 512 + MAX_PARAMETER_NAME_BYTES;
fn curve_storage(payload: usize, keys: usize, curves: usize) -> usize {
    payload + keys * CURVE_KEY_STORAGE + curves * CURVE_STORAGE
}

#[derive(Debug, Default)]
pub(super) struct Confirmed {
    values: BTreeMap<String, [u8; 32]>,
    curves: BTreeMap<String, BytesCurveIdentity>,
}

impl Confirmed {
    pub(super) fn forget_value(&mut self, name: &str) {
        self.values.remove(name);
    }

    pub(super) fn forget_curve(&mut self, name: &str) {
        self.curves.remove(name);
    }

    pub(super) fn forget_inactive_curves(
        &mut self,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
    ) {
        self.curves.retain(|name, _| {
            parameters.get(name).is_some_and(|binding| {
                matches!(
                    binding.query_mode,
                    OpenFxParameterQueryMode::HeldBytes { .. }
                )
            })
        });
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    entries: Vec<Entry>,
    curves: Vec<CurveReference>,
    bytes: usize,
    backing: Option<Backing>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) len: usize,
    pub(super) sha256: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CurveReference {
    name: String,
    identity: BytesCurveIdentity,
    /// Absent only for an already-confirmed snapshot.
    keys: Option<Vec<CurveKey>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CurveKey {
    time: TimelineTime,
    len: usize,
    sha256: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Backing {
    #[cfg(not(target_os = "macos"))]
    File { path: PathBuf },
    #[cfg(target_os = "macos")]
    Fileport { ticket: u64 },
}

pub(super) struct Update<'a> {
    values: Vec<(&'a str, &'a ParameterBytes)>,
    curves: Vec<CurveReference>,
    changed_curves: Vec<&'a EffectBinaryCurve>,
    bytes: usize,
    new_curve_payload: usize,
    new_curve_keys: usize,
    resulting_curve_storage: usize,
}

pub(super) struct Delivery {
    manifest: Manifest,
    file: Option<source_frames::DeliveryBacking>,
    pub(super) resulting_curve_storage: usize,
}

fn extent(bytes: usize) -> Result<usize, OpenFxHostError> {
    #[cfg(target_os = "macos")]
    return anonymous_frame::physical_extent(bytes).map_err(control_error);
    #[cfg(not(target_os = "macos"))]
    Ok(bytes)
}

impl<'a> Update<'a> {
    pub(super) fn plan(
        parameters: &'a BTreeMap<String, OpenFxParameterBinding>,
        confirmed: &Confirmed,
        support: OpenFxBytesSupport,
    ) -> Result<Self, OpenFxHostError> {
        let mut total = 0;
        let mut key_count = 0;
        let mut raw_curves = 0;
        let mut new_curve_payload = 0;
        let mut new_curve_keys = 0;
        let mut bytes = 0;
        let mut values = Vec::new();
        let mut curves = Vec::new();
        let mut changed_curves = Vec::new();
        for (name, binding) in parameters {
            let OpenFxParameterValue::Bytes(value) = &binding.value else {
                continue;
            };
            match &binding.query_mode {
                OpenFxParameterQueryMode::Constant {}
                    if support != OpenFxBytesSupport::Disabled =>
                {
                    let len = value.as_slice().len();
                    total = bounded_sum(total, len, MAX_PARAMETER_BYTES)?;
                    if confirmed.values.get(name) != Some(&value.sha256()) {
                        values.push((name.as_str(), value));
                        bytes += len;
                    }
                }
                OpenFxParameterQueryMode::HeldBytes { curve, time_scale }
                    if support == OpenFxBytesSupport::Animated =>
                {
                    let identity =
                        BytesCurveIdentity { digest: curve.digest(), time_scale: *time_scale };
                    let count = curve.keys().len();
                    key_count = bounded_sum(key_count, count, MAX_OPENFX_BYTES_KEYS)?;
                    let curve_bytes = curve.payload_bytes();
                    total = bounded_sum(total, curve_bytes, MAX_PARAMETER_BYTES)?;
                    raw_curves += curve_bytes;
                    let keys = if confirmed.curves.get(name) == Some(&identity) {
                        None
                    } else {
                        bytes += curve_bytes;
                        new_curve_payload += curve_bytes;
                        new_curve_keys += count;
                        changed_curves.push(curve.as_ref());
                        Some(
                            curve
                                .keys()
                                .map(|(time, value)| CurveKey {
                                    time,
                                    len: value.as_slice().len(),
                                    sha256: value.sha256(),
                                })
                                .collect(),
                        )
                    };
                    curves.push(CurveReference { name: name.clone(), identity, keys });
                }
                _ => {
                    return Err(invalid(
                        "OpenFX Bytes binding differs from its startup capability",
                    ))
                }
            }
        }
        let resulting_curve_storage = curve_storage(raw_curves, key_count, curves.len());
        Ok(Self {
            values,
            curves,
            changed_curves,
            bytes,
            new_curve_payload,
            new_curve_keys,
            resulting_curve_storage,
        })
    }

    pub(super) fn resulting_curve_storage(&self) -> usize {
        self.resulting_curve_storage
    }

    pub(super) fn transient_bytes(&self) -> Result<usize, OpenFxHostError> {
        let entries: usize =
            self.values.iter().map(|(name, _)| size_of::<Entry>() + name.len()).sum();
        let curves: usize = self
            .curves
            .iter()
            .map(|curve| {
                size_of::<CurveReference>()
                    + curve.name.len()
                    + curve.keys.as_ref().map_or(0, |keys| keys.len() * size_of::<CurveKey>())
            })
            .sum();
        // The worker builds a new map while its old map is still live.
        // Reused curves share the same key buffers and query context.
        let replacement = curve_storage(
            self.new_curve_payload,
            self.new_curve_keys,
            self.curves.len(),
        );
        extent(self.bytes)?
            .checked_add(entries + curves + replacement)
            .ok_or_else(|| invalid("OpenFX Bytes transfer admission overflows"))
    }

    pub(super) fn has_file(&self) -> bool {
        self.bytes != 0
    }

    pub(super) fn stage(
        self,
        #[cfg(target_os = "macos")] transfer: Option<&mut source_transfer::Sender>,
        checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Option<Delivery>, OpenFxHostError> {
        if self.values.is_empty() && self.curves.is_empty() {
            return Ok(None);
        }
        let entries = self
            .values
            .iter()
            .map(|(name, value)| Entry {
                name: (*name).to_owned(),
                len: value.as_slice().len(),
                sha256: value.sha256(),
            })
            .collect();
        let (file, backing) = if self.bytes == 0 {
            (None, None)
        } else {
            #[cfg(not(target_os = "macos"))]
            {
                let mut target = tempfile::NamedTempFile::new().map_err(control_error)?;
                self.copy_to(target.as_file_mut(), checkpoint)?;
                let backing = Backing::File { path: target.path().to_owned() };
                (
                    Some(source_frames::DeliveryBacking::File(target)),
                    Some(backing),
                )
            }
            #[cfg(target_os = "macos")]
            {
                let transfer =
                    transfer.ok_or_else(|| invalid("OpenFX Bytes has no descriptor sender"))?;
                let (writer, reader) =
                    anonymous_frame::create_read_delivery(self.bytes).map_err(control_error)?;
                // SAFETY: the fresh shared object has its final extent. The only
                // writable view drops before the reader reaches the worker.
                let mut map =
                    unsafe { memmap2::MmapOptions::new().len(self.bytes).map_mut(&writer) }
                        .map_err(control_error)?;
                self.copy_to(&mut &mut map[..], checkpoint)?;
                let backing = Backing::Fileport { ticket: transfer.reserve()? };
                (
                    Some(source_frames::DeliveryBacking::Shared(reader)),
                    Some(backing),
                )
            }
        };
        checkpoint()?;
        Ok(Some(Delivery {
            manifest: Manifest {
                entries,
                curves: self.curves,
                bytes: self.bytes,
                backing,
            },
            file,
            resulting_curve_storage: self.resulting_curve_storage,
        }))
    }

    fn copy_to(
        &self,
        target: &mut impl Write,
        checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<(), OpenFxHostError> {
        for value in self.values.iter().map(|(_, value)| *value).chain(
            self.changed_curves
                .iter()
                .flat_map(|curve| curve.keys().map(|(_, value)| value)),
        ) {
            for chunk in value.as_slice().chunks(BLOCK) {
                checkpoint()?;
                target.write_all(chunk).map_err(control_error)?;
            }
        }
        Ok(())
    }
}

impl Delivery {
    pub(super) fn publish(
        self,
        #[cfg(target_os = "macos")] transfer: Option<&source_transfer::Sender>,
        pending: &mut Vec<source_frames::DeliveryBacking>,
    ) -> Result<Manifest, OpenFxHostError> {
        if let Some(file) = self.file {
            #[cfg(target_os = "macos")]
            if let (
                source_frames::DeliveryBacking::Shared(reader),
                Some(Backing::Fileport { ticket }),
            ) = (&file, &self.manifest.backing)
            {
                transfer
                    .ok_or_else(|| invalid("OpenFX Bytes has no descriptor sender"))?
                    .send(reader, *ticket)?;
            }
            pending.push(file);
        }
        Ok(self.manifest)
    }
}

impl Manifest {
    /// Invalidate only once the control request may reach the worker.
    /// Staging a backing alone cannot replace a previously installed value.
    pub(super) fn invalidate_confirmations(&self, confirmed: &mut Confirmed) {
        for entry in &self.entries {
            confirmed.forget_value(&entry.name);
        }
        for curve in &self.curves {
            confirmed.forget_value(&curve.name);
            if curve.keys.is_some() {
                confirmed.forget_curve(&curve.name);
            }
        }
    }

    pub(super) fn contains_all(&self, writes: &[super::private_state_bytes::WriteReceipt]) -> bool {
        use super::private_state_bytes::WriteReceipt;
        writes.iter().all(|write| match write {
            WriteReceipt::Set { entry, key_time: None } => self.entries.contains(entry),
            WriteReceipt::Set { entry, key_time: Some(frame) } => self.curves.iter().any(|curve| {
                curve.name == entry.name
                    && curve.keys.as_ref().is_some_and(|keys| {
                        keys.iter().any(|key| {
                            key.len == entry.len
                                && key.sha256 == entry.sha256
                                && key.time.to_frame_coordinate(curve.identity.frame_rate())
                                    == Ok(*frame)
                        })
                    })
            }),
            WriteReceipt::Replace { base, base_key, keys } => {
                if keys.is_empty() {
                    return base_key.is_none() && self.entries.contains(base);
                }
                self.curves.iter().any(|curve| {
                    curve.name == base.name
                        && curve.keys.as_ref().is_some_and(|committed| {
                            committed.len() == keys.len()
                                && committed.iter().zip(keys).all(|(left, right)| {
                                    left.len == right.len
                                        && left.sha256 == right.sha256
                                        && left
                                            .time
                                            .to_frame_coordinate(curve.identity.frame_rate())
                                            == Ok(right.frame)
                                })
                        })
                })
            }
            WriteReceipt::RemoveKey { name, frame } => {
                match self.curves.iter().find(|curve| curve.name == *name) {
                    Some(curve) => curve.keys.as_ref().is_some_and(|keys| {
                        keys.iter().all(|key| {
                            key.time
                                .to_frame_coordinate(curve.identity.frame_rate())
                                .is_ok_and(|time| time != *frame)
                        })
                    }),
                    None => self.entries.iter().any(|entry| entry.name == *name),
                }
            }
        })
    }

    pub(super) fn confirm(&self, confirmed: &mut Confirmed, accept_values: bool) {
        if accept_values {
            for entry in &self.entries {
                confirmed.values.insert(entry.name.clone(), entry.sha256);
            }
        }
        // A settled worker installs these immutable owners even if the
        // later output grant is refused or the plugin blocks publication.
        for curve in &self.curves {
            confirmed.curves.insert(curve.name.clone(), curve.identity);
        }
    }

    fn validate(
        &self,
        ordinary: &BTreeMap<String, OpenFxParameterBinding>,
        support: OpenFxBytesSupport,
    ) -> Result<(), OpenFxHostError> {
        if support == OpenFxBytesSupport::Disabled
            || (!self.curves.is_empty() && support != OpenFxBytesSupport::Animated)
            || (self.entries.is_empty() && self.curves.is_empty())
            || ordinary
                .len()
                .saturating_add(self.entries.len())
                .saturating_add(self.curves.len())
                > MAX_PARAMETERS
            || self.curves.len() > MAX_OPENFX_BYTES_KEYS
            || self.bytes > MAX_PARAMETER_BYTES
            || (self.bytes != 0) != self.backing.is_some()
        {
            return Err(invalid("OpenFX Bytes transfer differs from its admission"));
        }
        let mut sum = 0_usize;
        let mut previous = "";
        for entry in &self.entries {
            if !valid_parameter_name(&entry.name)
                || entry.name.as_str() <= previous
                || ordinary.contains_key(&entry.name)
            {
                return Err(invalid(
                    "OpenFX Bytes contains an invalid or duplicate name",
                ));
            }
            previous = &entry.name;
            sum = bounded_sum(sum, entry.len, self.bytes)?;
        }
        let mut previous = "";
        let mut keys_total = 0;
        for curve in &self.curves {
            if !valid_parameter_name(&curve.name)
                || curve.name.as_str() <= previous
                || ordinary.contains_key(&curve.name)
                || self.entries.binary_search_by(|entry| entry.name.cmp(&curve.name)).is_ok()
            {
                return Err(invalid(
                    "OpenFX Bytes curve contains an invalid or duplicate name",
                ));
            }
            previous = &curve.name;
            if let Some(keys) = &curve.keys {
                if keys.is_empty() {
                    return Err(invalid("OpenFX Bytes curve has no keys"));
                }
                keys_total = bounded_sum(keys_total, keys.len(), MAX_OPENFX_BYTES_KEYS)?;
                for key in keys {
                    sum = bounded_sum(sum, key.len, self.bytes)?;
                }
            }
        }
        if sum != self.bytes {
            return Err(invalid("OpenFX Bytes attachment contains unclaimed data"));
        }
        Ok(())
    }

    pub(super) fn open<'a>(
        &'a self,
        ordinary: &BTreeMap<String, OpenFxParameterBinding>,
        support: OpenFxBytesSupport,
        #[cfg(target_os = "macos")] receiver: Option<&source_transfer::Receiver>,
        checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Mapped<'a>, OpenFxHostError> {
        self.validate(ordinary, support)?;
        let map = if let Some(backing) = &self.backing {
            let file = match backing {
                #[cfg(not(target_os = "macos"))]
                Backing::File { path } => {
                    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().len() > 4096 {
                        return Err(invalid("invalid OpenFX Bytes backing path"));
                    }
                    fs::File::open(path).map_err(control_error)?
                }
                #[cfg(target_os = "macos")]
                Backing::Fileport { ticket } => receiver
                    .ok_or_else(|| invalid("OpenFX Bytes has no descriptor receiver"))?
                    .receive(*ticket, source_transfer::Access::ReadOnly)?,
            };
            let metadata = file.metadata().map_err(control_error)?;
            if metadata.len() != extent(self.bytes)? as u64 {
                return Err(invalid("OpenFX Bytes backing has the wrong extent"));
            }
            #[cfg(not(target_os = "macos"))]
            if !metadata.is_file() {
                return Err(invalid("OpenFX Bytes backing must be a regular file"));
            }
            // SAFETY: the supervisor keeps the exact backing alive and
            // immutable from publication until the worker finishes this action.
            Some(
                unsafe { memmap2::MmapOptions::new().len(self.bytes).map(&file) }
                    .map_err(control_error)?,
            )
        } else {
            None
        };
        let mapped = Mapped { manifest: self, map };
        for (entry, (_, bytes)) in self.entries.iter().zip(mapped.values()) {
            checkpoint()?;
            let mut sha = Sha256::new();
            for chunk in bytes.chunks(BLOCK) {
                checkpoint()?;
                sha.update(chunk);
            }
            if <[u8; 32]>::from(sha.finalize()) != entry.sha256 {
                return Err(invalid("OpenFX Bytes attachment digest differs"));
            }
        }
        Ok(mapped)
    }
}

/// Names and read-only data are borrowed by the FFI arena within one action.
pub(super) struct Mapped<'a> {
    manifest: &'a Manifest,
    map: Option<memmap2::Mmap>,
}

impl Mapped<'_> {
    pub(super) fn values(&self) -> impl ExactSizeIterator<Item = (&str, &[u8])> {
        let mut offset = 0;
        let bytes = self.map.as_deref().unwrap_or_default();
        self.manifest.entries.iter().map(move |entry| {
            let start = offset;
            offset += entry.len;
            (entry.name.as_str(), &bytes[start..offset])
        })
    }

    pub(super) fn resolve_curves(
        &self,
        previous: &BTreeMap<String, Arc<QueryContext>>,
        frame_rate: f64,
        revision: u64,
        checkpoint: &mut impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<(BTreeMap<String, Arc<QueryContext>>, usize), OpenFxHostError> {
        let references = &self.manifest.curves;
        let mut raw_bytes = 0;
        let mut key_count = 0;
        for reference in references {
            if reference.identity.frame_rate().to_f64() != frame_rate {
                return Err(invalid(
                    "Bytes curve grid does not match the render frame rate",
                ));
            }
            let (len, count) = match &reference.keys {
                Some(keys) => (keys.iter().map(|key| key.len).sum(), keys.len()),
                None => {
                    let cached = cached_curve(previous, reference)?;
                    let source = cached.held_bytes().expect("validated Bytes query");
                    (source.bytes, source.times.len())
                }
            };
            raw_bytes = bounded_sum(raw_bytes, len, MAX_PARAMETER_BYTES)?;
            key_count = bounded_sum(key_count, count, MAX_OPENFX_BYTES_KEYS)?;
        }

        let mut offset = self.manifest.entries.iter().map(|entry| entry.len).sum::<usize>();
        let body = self.map.as_deref().unwrap_or_default();
        let mut resolved = BTreeMap::new();
        for reference in references {
            checkpoint()?;
            let context = if let Some(keys) = &reference.keys {
                let mut times = Vec::with_capacity(keys.len());
                let mut values = Vec::with_capacity(keys.len());
                let start = offset;
                for key in keys {
                    let time = key
                        .time
                        .to_frame_coordinate(reference.identity.frame_rate())
                        .map_err(|error| invalid(error.to_string()))?;
                    if !time.is_finite() || times.last().is_some_and(|previous| *previous >= time) {
                        return Err(invalid(
                            "OpenFX Bytes keys collapse or are not in frame order",
                        ));
                    }
                    times.push(time);
                    let end = offset + key.len;
                    let mut sha = Sha256::new();
                    let mut value = Vec::with_capacity(key.len);
                    for chunk in body[offset..end].chunks(BLOCK) {
                        checkpoint()?;
                        value.extend_from_slice(chunk);
                        sha.update(chunk);
                    }
                    if <[u8; 32]>::from(sha.finalize()) != key.sha256 {
                        return Err(invalid("OpenFX Bytes curve payload digest differs"));
                    }
                    values.push(value.into_boxed_slice());
                    offset = end;
                }
                if EffectBinaryCurve::content_digest(keys.iter().map(|key| (key.time, key.sha256)))
                    != reference.identity.digest
                {
                    return Err(invalid("OpenFX Bytes curve identity differs"));
                }
                Arc::new(QueryContext::prepare_held_bytes(
                    HeldBytesQuery {
                        identity: reference.identity,
                        times,
                        values,
                        bytes: offset - start,
                    },
                    revision,
                ))
            } else {
                Arc::clone(cached_curve(previous, reference)?)
            };
            resolved.insert(reference.name.clone(), context);
        }
        let retained = curve_storage(raw_bytes, key_count, references.len());
        Ok((resolved, retained))
    }
}

fn bounded_sum(total: usize, len: usize, limit: usize) -> Result<usize, OpenFxHostError> {
    total
        .checked_add(len)
        .filter(|sum| *sum <= limit)
        .ok_or_else(|| invalid("OpenFX Bytes snapshot or attachment exceeds its budget"))
}

fn cached_curve<'a>(
    previous: &'a BTreeMap<String, Arc<QueryContext>>,
    reference: &CurveReference,
) -> Result<&'a Arc<QueryContext>, OpenFxHostError> {
    previous
        .get(&reference.name)
        .filter(|context| {
            context.held_bytes().is_some_and(|source| source.identity == reference.identity)
        })
        .ok_or_else(|| invalid("OpenFX Bytes curve reference has no matching installed snapshot"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_curve_references_require_the_installed_content_and_time_grid() {
        let sha256 = Sha256::digest([]).into();
        let identity = BytesCurveIdentity {
            digest: EffectBinaryCurve::content_digest([(TimelineTime::ZERO, sha256)]),
            time_scale: mondrian_core::TimeScale::ONE,
        };
        let mut manifest = Manifest {
            entries: Vec::new(),
            curves: vec![CurveReference {
                name: "payload".into(),
                identity,
                keys: Some(vec![CurveKey { time: TimelineTime::ZERO, len: 0, sha256 }]),
            }],
            bytes: 0,
            backing: None,
        };
        let ordinary = BTreeMap::new();
        let previous = BTreeMap::new();
        let resolve = |manifest: &Manifest, previous: &BTreeMap<_, _>, rate, revision| {
            manifest
                .open(
                    &ordinary,
                    OpenFxBytesSupport::Animated,
                    #[cfg(target_os = "macos")]
                    None,
                    &mut || Ok(()),
                )?
                .resolve_curves(previous, rate, revision, &mut || Ok(()))
        };
        let (installed, retained) = resolve(&manifest, &previous, 1.0, 1).unwrap();
        assert_eq!(retained, CURVE_STORAGE + CURVE_KEY_STORAGE);
        assert!(resolve(&manifest, &previous, 2.0, 1).is_err());
        manifest.curves[0].identity.digest[0] ^= 1;
        assert!(resolve(&manifest, &previous, 1.0, 1).is_err());
        manifest.curves[0].identity = identity;
        manifest.curves[0].keys = None;
        assert!(resolve(&manifest, &previous, 1.0, 2).is_err());
        let (reused, again) = resolve(&manifest, &installed, 1.0, 2).unwrap();
        assert_eq!(again, retained);
        assert!(Arc::ptr_eq(&reused["payload"], &installed["payload"]));
        assert_eq!(reused["payload"].revision, 1);
    }

    #[test]
    fn bytes_attachment_validates_content_and_retries_unconfirmed_changes() {
        #[cfg(target_os = "macos")]
        let (mut sender, receiver) = source_transfer::test_pair();
        let old = BTreeMap::from([(
            "value".into(),
            OpenFxParameterBinding::constant(OpenFxParameterValue::Bytes(
                ParameterBytes::new(vec![1, 2, 3, 4]).unwrap(),
            )),
        )]);
        let new = BTreeMap::from([
            (
                "empty".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Bytes(
                    ParameterBytes::new(vec![]).unwrap(),
                )),
            ),
            (
                "value".into(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Bytes(
                    ParameterBytes::new(vec![1, 2, 3, 5]).unwrap(),
                )),
            ),
        ]);
        let wire = BTreeMap::new();
        let mut confirmed = Confirmed {
            values: BTreeMap::from([("value".into(), Sha256::digest([1_u8, 2, 3, 4]).into())]),
            ..Confirmed::default()
        };
        assert!(!Update::plan(&old, &confirmed, OpenFxBytesSupport::Static).unwrap().has_file());
        assert!(Update::plan(&new, &confirmed, OpenFxBytesSupport::Disabled).is_err());

        let mut pending = Vec::new();
        let delivery = Update::plan(&new, &confirmed, OpenFxBytesSupport::Static)
            .unwrap()
            .stage(
                #[cfg(target_os = "macos")]
                Some(&mut sender),
                &mut || Ok(()),
            )
            .unwrap()
            .unwrap();
        let manifest = delivery
            .publish(
                #[cfg(target_os = "macos")]
                Some(&sender),
                &mut pending,
            )
            .unwrap();
        assert!(!Update::plan(&old, &confirmed, OpenFxBytesSupport::Static).unwrap().has_file());
        manifest.invalidate_confirmations(&mut confirmed);
        assert!(Update::plan(&old, &confirmed, OpenFxBytesSupport::Static).unwrap().has_file());
        let mapped = manifest
            .open(
                &wire,
                OpenFxBytesSupport::Static,
                #[cfg(target_os = "macos")]
                Some(&receiver),
                &mut || Ok(()),
            )
            .unwrap();
        let values: Vec<_> = mapped.values().collect();
        assert_eq!(values, [("empty", &[][..]), ("value", &[1, 2, 3, 5])]);
        assert_eq!(pending.len(), 1);
        drop(mapped);

        let mut rejected: Manifest =
            serde_json::from_slice(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        rejected.entries[0].len = rejected.bytes + 1;
        assert!(rejected.validate(&wire, OpenFxBytesSupport::Static).is_err());
        rejected.entries[0].len = 0;
        rejected.entries.swap(0, 1);
        assert!(rejected.validate(&wire, OpenFxBytesSupport::Static).is_err());

        manifest.confirm(&mut confirmed, true);
        let repeated = Update::plan(&new, &confirmed, OpenFxBytesSupport::Static).unwrap();
        assert_eq!(repeated.transient_bytes().unwrap(), 0);
        assert!(repeated
            .stage(
                #[cfg(target_os = "macos")]
                Some(&mut sender),
                &mut || Ok(()),
            )
            .unwrap()
            .is_none());
    }
}

#[cfg(test)]
mod native_tests;
