use super::{
    MusicalBarAnchor, MusicalTimeReference, MusicalTimeReferenceError, MusicalTimeSignature,
};
use crate::timeline_time::{gcd_u128, normalize_i128};
use crate::{
    AudioSamplePosition, AudioSampleRate, AudioSampleRounding, AudioTimeError, AuthoringFootprint,
    AuthoringFootprintCollector, AuthoringFootprintError, AuthoringList, TimelineTime,
    TimelineTimeError,
};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};
use std::ops::Range;
use std::sync::Arc;

/// An authored change to the duration of a quarter note at an exact Sequence time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MusicalTempoChange {
    time: TimelineTime,
    quarter_note_duration: TimelineTime,
}

impl MusicalTempoChange {
    /// Construct a step with a positive quarter-note duration.
    pub fn new(
        time: TimelineTime,
        quarter_note_duration: TimelineTime,
    ) -> Result<Self, MusicalTimeReferenceError> {
        if quarter_note_duration <= TimelineTime::ZERO {
            return Err(MusicalTimeReferenceError::NonPositiveQuarterNoteDuration);
        }
        Ok(Self { time, quarter_note_duration })
    }

    /// Exact time of the change in the owning Sequence.
    pub const fn time(self) -> TimelineTime {
        self.time
    }

    /// Quarter-note duration from this time onward.
    pub const fn quarter_note_duration(self) -> TimelineTime {
        self.quarter_note_duration
    }
}

impl<'de> Deserialize<'de> for MusicalTempoChange {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            time: TimelineTime,
            quarter_note_duration: TimelineTime,
        }
        let fields = Fields::deserialize(deserializer)?;
        Self::new(fields.time, fields.quarter_note_duration).map_err(D::Error::custom)
    }
}

impl AuthoringFootprint for MusicalTempoChange {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.time)?;
        collector.collect(&self.quarter_note_duration)
    }
}

/// An authored time signature effective at an exact Sequence time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicalMeterChange {
    /// The change starts a bar here, including when the preceding bar is partial.
    pub time: TimelineTime,
    /// Time signature from this point onward.
    pub signature: MusicalTimeSignature,
}

impl AuthoringFootprint for MusicalMeterChange {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.time)?;
        collector.collect(&self.signature)
    }
}

/// One Sequence's quarter-note origin, initial tempo and meter, and their authored changes.
///
/// The initial duration applies before the first change. Quarter note zero
/// anchors the integral in both directions, even when changes precede it.
/// Constant timelines serialize with the same fields as a musical reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MusicalTimeline {
    #[serde(flatten)]
    basis: MusicalTimeReference,
    #[serde(skip_serializing_if = "Option::is_none")]
    tempo_changes: Option<AuthoringList<MusicalTempoChange>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meter_changes: Option<AuthoringList<MusicalMeterChange>>,
}

impl From<MusicalTimeReference> for MusicalTimeline {
    fn from(basis: MusicalTimeReference) -> Self {
        Self {
            basis: basis.with_time_signature(basis.time_signature()),
            tempo_changes: None,
            meter_changes: None,
        }
    }
}

impl MusicalTimeline {
    /// Bind a strictly increasing set of changes to an authored origin, initial duration and meter.
    pub fn with_tempo_changes(
        basis: MusicalTimeReference,
        changes: AuthoringList<MusicalTempoChange>,
    ) -> Result<Self, MusicalTimelineError> {
        for (index, pair) in changes.windows(2).enumerate() {
            if pair[0].time >= pair[1].time {
                return Err(MusicalTimelineError::ChangeOrder { index: index + 1 });
            }
        }
        Ok(Self {
            tempo_changes: (!changes.is_empty()).then_some(changes),
            ..basis.into()
        })
    }

    /// Authored Sequence coordinate of beat zero.
    pub const fn quarter_note_zero(&self) -> TimelineTime {
        self.basis.quarter_note_zero()
    }

    /// Quarter-note duration before the first change.
    pub const fn initial_quarter_note_duration(&self) -> TimelineTime {
        self.basis.quarter_note_duration()
    }

    /// Optional initial meter with its grid anchored at beat zero.
    pub const fn time_signature(&self) -> Option<MusicalTimeSignature> {
        self.basis.time_signature()
    }

    /// Replace the origin, initial duration or meter while preserving the authored changes.
    pub fn with_reference(mut self, basis: MusicalTimeReference) -> Self {
        self.basis = basis.with_time_signature(basis.time_signature());
        self
    }

    /// Prospective prepared backing bytes before sample-grid coalescing.
    pub fn prepared_change_storage_bytes(&self) -> Option<usize> {
        change_storage_bytes(self.tempo_changes().len().checked_add(self.meter_changes().len())?)
    }

    /// The exact authored change list in Sequence order.
    pub fn tempo_changes(&self) -> &[MusicalTempoChange] {
        self.tempo_changes.as_ref().map_or(&[], AuthoringList::as_ref)
    }

    /// Replace the authored meter changes, retaining tempo and the initial meter.
    pub fn with_meter_changes(
        mut self,
        changes: AuthoringList<MusicalMeterChange>,
    ) -> Result<Self, MusicalTimelineError> {
        for (index, pair) in changes.windows(2).enumerate() {
            if pair[0].time >= pair[1].time {
                return Err(MusicalTimelineError::MeterChangeOrder { index: index + 1 });
            }
        }
        self.meter_changes = (!changes.is_empty()).then_some(changes);
        Ok(self)
    }

    /// The exact authored meter changes in Sequence order.
    pub fn meter_changes(&self) -> &[MusicalMeterChange] {
        self.meter_changes.as_ref().map_or(&[], AuthoringList::as_ref)
    }

    /// The existing constant reference when there are no authored changes.
    pub const fn constant_reference(&self) -> Option<MusicalTimeReference> {
        if self.tempo_changes.is_none() && self.meter_changes.is_none() {
            Some(self.basis)
        } else {
            None
        }
    }

    /// Prepare exact affine references and the sample at which each becomes active.
    ///
    /// Integrate at the authored times before rounding boundaries to samples.
    /// A change becomes visible at the first sample on or after its time.
    pub fn prepare(
        &self,
        rate: AudioSampleRate,
    ) -> Result<PreparedMusicalTimeline, MusicalTimelineError> {
        let steps = self.tempo_changes();
        let pivot = steps.partition_point(|step| step.time <= self.quarter_note_zero());
        let duration_at = |segment: usize| {
            segment.checked_sub(1).map_or(self.initial_quarter_note_duration(), |index| {
                steps[index].quarter_note_duration
            })
        };
        let anchor = MusicalTimeReference {
            quarter_note_duration: duration_at(pivot),
            ..self.basis
        };
        let mut initial = anchor;
        for segment in (0..pivot).rev() {
            initial = reanchor(initial, steps[segment].time, duration_at(segment))?;
        }

        let mut changes = Vec::new();
        let count = steps
            .len()
            .checked_add(self.meter_changes().len())
            .ok_or(MusicalTimelineError::Allocation)?;
        changes.try_reserve_exact(count).map_err(|_| MusicalTimelineError::Allocation)?;
        let mut tempos = steps.iter().peekable();
        let mut meters = self.meter_changes().iter().peekable();
        let mut reference = initial;
        while let Some(time) = tempos
            .peek()
            .map(|step| step.time)
            .into_iter()
            .chain(meters.peek().map(|step| step.time))
            .min()
        {
            if let Some(step) = tempos.next_if(|step| step.time == time) {
                reference = reanchor(reference, time, step.quarter_note_duration)?;
            }
            if let Some(step) = meters.next_if(|step| step.time == time) {
                reference = change_meter(reference, time, step.signature)?;
            }
            changes.push(project_change(time, reference, rate)?);
        }
        // Multiple exact changes can fall before the same sample. Keep the
        // final reference there, which has already integrated every interval.
        changes.dedup_by(|later, earlier| {
            if later.sample == earlier.sample {
                earlier.reference = later.reference;
                true
            } else {
                false
            }
        });
        let mut previous = initial;
        changes.retain(|change| {
            std::mem::replace(&mut previous, change.reference) != change.reference
        });
        Ok(PreparedMusicalTimeline {
            rate,
            initial,
            changes: (!changes.is_empty()).then(|| Arc::from(changes)),
        })
    }
}

impl<'de> Deserialize<'de> for MusicalTimeline {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            quarter_note_zero: TimelineTime,
            quarter_note_duration: TimelineTime,
            time_signature: Option<MusicalTimeSignature>,
            tempo_changes: Option<AuthoringList<MusicalTempoChange>>,
            meter_changes: Option<AuthoringList<MusicalMeterChange>>,
        }
        let fields = Fields::deserialize(deserializer)?;
        let basis =
            MusicalTimeReference::new(fields.quarter_note_zero, fields.quarter_note_duration)
                .map_err(D::Error::custom)?
                .with_time_signature(fields.time_signature);
        Self::with_tempo_changes(basis, fields.tempo_changes.unwrap_or_default())
            .and_then(|timeline| {
                timeline.with_meter_changes(fields.meter_changes.unwrap_or_default())
            })
            .map_err(D::Error::custom)
    }
}

impl AuthoringFootprint for MusicalTimeline {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.basis)?;
        collector.collect(&self.tempo_changes)?;
        collector.collect(&self.meter_changes)
    }
}

/// A reference effective from an exact signed sample on the prepared signal grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleMusicalChange {
    /// First sample using this reference.
    pub sample: i64,
    /// Exact beat, tempo and meter projection for this segment.
    pub reference: MusicalTimeReference,
}

/// Prepared musical timeline on one audio sample grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMusicalTimeline {
    rate: AudioSampleRate,
    initial: MusicalTimeReference,
    changes: Option<Arc<[SampleMusicalChange]>>,
}

impl PreparedMusicalTimeline {
    /// Prepare a constant reference without allocating a change list.
    pub const fn constant(rate: AudioSampleRate, reference: MusicalTimeReference) -> Self {
        Self { rate, initial: reference, changes: None }
    }

    /// Rate used to project the authored change boundaries.
    pub const fn sample_rate(&self) -> AudioSampleRate {
        self.rate
    }

    /// Initial reference when the prepared timeline has no musical changes.
    pub const fn constant_reference(&self) -> Option<MusicalTimeReference> {
        if self.changes.is_none() {
            Some(self.initial)
        } else {
            None
        }
    }

    /// The prepared change list on this rate's sample grid.
    pub fn changes(&self) -> &[SampleMusicalChange] {
        self.changes.as_deref().unwrap_or(&[])
    }

    /// Bytes held by the shared change allocation, excluding allocator overhead.
    pub fn change_storage_bytes(&self) -> Option<usize> {
        change_storage_bytes(self.changes().len())
    }

    /// Whether two handles borrow the same prepared change owner.
    pub fn shares_preparation_with(&self, other: &Self) -> bool {
        self.rate == other.rate
            && self.initial == other.initial
            && match (&self.changes, &other.changes) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }

    /// Maximum number of changes strictly inside a block of this size.
    pub fn maximum_interior_changes(&self, block_frames: usize) -> usize {
        let Some(span) = block_frames.checked_sub(2) else {
            return 0;
        };
        let mut start = 0;
        let mut maximum = 0;
        let changes = self.changes();
        for (end, change) in changes.iter().enumerate() {
            while change.sample.abs_diff(changes[start].sample) > span as u64 {
                start += 1;
            }
            maximum = maximum.max(end - start + 1);
        }
        maximum
    }

    /// Reference effective at the supplied signed signal sample.
    pub fn reference_at(&self, sample: i64) -> MusicalTimeReference {
        let changes = self.changes();
        let index = changes.partition_point(|change| change.sample <= sample);
        index.checked_sub(1).map_or(self.initial, |index| changes[index].reference)
    }

    /// Borrow the changes strictly inside a signal block's sample range.
    ///
    /// Use [`Self::reference_at`] for the initial sample of the block.
    pub fn changes_inside(&self, samples: Range<i64>) -> &[SampleMusicalChange] {
        let changes = self.changes();
        let start = changes.partition_point(|change| change.sample <= samples.start);
        let end = changes.partition_point(|change| change.sample < samples.end);
        changes.get(start..end).unwrap_or(&[])
    }
}

fn change_storage_bytes(count: usize) -> Option<usize> {
    if count == 0 {
        return Some(0);
    }
    // Arc's strong/weak counters followed by its exactly sized slice.
    let header = std::alloc::Layout::array::<usize>(2).ok()?;
    let slice = std::alloc::Layout::array::<SampleMusicalChange>(count).ok()?;
    Some(header.extend(slice).ok()?.0.pad_to_align().size())
}

impl Serialize for PreparedMusicalTimeline {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Fields<'a> {
            sample_rate: u32,
            initial: MusicalTimeReference,
            changes: &'a [SampleMusicalChange],
        }
        Fields {
            sample_rate: self.rate.hz(),
            initial: self.initial,
            changes: self.changes(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PreparedMusicalTimeline {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            sample_rate: u32,
            initial: MusicalTimeReference,
            changes: Vec<SampleMusicalChange>,
        }
        let fields = Fields::deserialize(deserializer)?;
        let rate = AudioSampleRate::new(fields.sample_rate).map_err(D::Error::custom)?;
        if fields.changes.windows(2).any(|pair| pair[0].sample >= pair[1].sample) {
            return Err(D::Error::custom("invalid prepared musical changes"));
        }
        Ok(Self {
            rate,
            initial: fields.initial,
            changes: (!fields.changes.is_empty()).then(|| Arc::from(fields.changes)),
        })
    }
}

/// Failure to form or prepare an exact musical timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MusicalTimelineError {
    /// Authored changes must be unique and in Sequence order.
    #[error("tempo change {index} does not follow the previous change")]
    ChangeOrder {
        /// First change out of order.
        index: usize,
    },
    /// Authored meter changes must be unique and in Sequence order.
    #[error("meter change {index} does not follow the previous change")]
    MeterChangeOrder {
        /// First change out of order.
        index: usize,
    },
    /// An exact affine reference could not be represented.
    #[error(transparent)]
    Time(#[from] TimelineTimeError),
    /// A change does not fit the signal sample grid.
    #[error(transparent)]
    Sample(#[from] AudioTimeError),
    /// Prepared change storage could not be allocated.
    #[error("cannot allocate prepared musical changes")]
    Allocation,
}

fn project_change(
    time: TimelineTime,
    reference: MusicalTimeReference,
    rate: AudioSampleRate,
) -> Result<SampleMusicalChange, AudioTimeError> {
    let sample =
        AudioSamplePosition::from_timeline_time(time, rate, AudioSampleRounding::Ceil)?.sample();
    Ok(SampleMusicalChange { sample, reference })
}

fn change_meter(
    old: MusicalTimeReference,
    time: TimelineTime,
    signature: MusicalTimeSignature,
) -> Result<MusicalTimeReference, TimelineTimeError> {
    use TimelineTimeError::Overflow;
    let (numerator, denominator) = scaled_elapsed(
        time,
        old.quarter_note_zero(),
        TimelineTime::ONE,
        old.quarter_note_duration(),
    )?;
    let quarter_note = normalize_i128(numerator, denominator)?;
    let number = match (old.time_signature(), old.bar_anchor()) {
        (Some(previous), Some(anchor)) => {
            let anchor_beat = anchor.quarter_note;
            let delta = i128::from(quarter_note.numerator())
                * i128::from(anchor_beat.denominator())
                - i128::from(anchor_beat.numerator()) * i128::from(quarter_note.denominator());
            let denominator =
                i128::from(quarter_note.denominator()) * i128::from(anchor_beat.denominator());
            let (n, d) = reduced_product(
                [delta.unsigned_abs(), u128::from(previous.denominator()), 1],
                [denominator as u128, 4 * u128::from(previous.numerator()), 1],
                delta < 0,
            )?;
            let complete = n.div_euclid(d);
            let next = complete + i128::from(n.rem_euclid(d) != 0);
            i64::try_from(i128::from(anchor.number).checked_add(next).ok_or(Overflow)?)
                .map_err(|_| Overflow)?
        }
        _ => 0,
    };
    Ok(old.with_meter(signature, MusicalBarAnchor { quarter_note, number }))
}

/// At a change T, solve (T - old_zero)/old_duration = (T - new_zero)/new_duration.
fn reanchor(
    old: MusicalTimeReference,
    time: TimelineTime,
    duration: TimelineTime,
) -> Result<MusicalTimeReference, TimelineTimeError> {
    use TimelineTimeError::Overflow;
    let time_denominator = i128::from(time.denominator());
    let (difference_numerator, difference_denominator) = scaled_elapsed(
        time,
        old.quarter_note_zero(),
        duration,
        old.quarter_note_duration(),
    )?;
    let common = gcd_u128(time_denominator as u128, difference_denominator as u128) as i128;
    // The reduced difference denominator divided by the common denominator
    // must divide the result denominator, so this conversion loses no valid zero.
    let time_factor = i64::try_from(difference_denominator / common).map_err(|_| Overflow)?;
    let elapsed_term =
        difference_numerator.checked_mul(time_denominator / common).ok_or(Overflow)?;
    let numerator = (i128::from(time.numerator()) * i128::from(time_factor))
        .checked_sub(elapsed_term)
        .ok_or(Overflow)?;
    let quarter_note_zero = normalize_i128(numerator, time_denominator * i128::from(time_factor))?;
    Ok(MusicalTimeReference {
        quarter_note_zero,
        quarter_note_duration: duration,
        ..old
    })
}

/// Compute (time - zero) * multiplier / divisor without narrowing intermediate ratios.
fn scaled_elapsed(
    time: TimelineTime,
    zero: TimelineTime,
    multiplier: TimelineTime,
    divisor: TimelineTime,
) -> Result<(i128, i128), TimelineTimeError> {
    let time_denominator = i128::from(time.denominator());
    let zero_denominator = i128::from(zero.denominator());
    let elapsed = i128::from(time.numerator()) * zero_denominator
        - i128::from(zero.numerator()) * time_denominator;

    reduced_product(
        [
            elapsed.unsigned_abs(),
            multiplier.numerator() as u128,
            divisor.denominator() as u128,
        ],
        [
            (time_denominator * zero_denominator) as u128,
            multiplier.denominator() as u128,
            divisor.numerator() as u128,
        ],
        elapsed < 0,
    )
}

fn reduced_product(
    mut numerators: [u128; 3],
    mut denominators: [u128; 3],
    negative: bool,
) -> Result<(i128, i128), TimelineTimeError> {
    use TimelineTimeError::Overflow;
    for numerator in &mut numerators {
        for denominator in &mut denominators {
            let divisor = gcd_u128(*numerator, *denominator);
            *numerator /= divisor;
            *denominator /= divisor;
        }
    }
    let product = |factors: [u128; 3]| {
        let value = factors.into_iter().try_fold(1_u128, u128::checked_mul).ok_or(Overflow)?;
        i128::try_from(value).map_err(|_| Overflow)
    };
    let numerator = product(numerators)?;
    Ok((
        if negative { -numerator } else { numerator },
        product(denominators)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(numerator: i64, denominator: i64) -> TimelineTime {
        TimelineTime::new(numerator, denominator).unwrap()
    }

    #[test]
    fn tempo_map_keeps_exact_phase_when_multiple_changes_project_to_one_sample() {
        let rate = 48_000;
        let duration = time(1, 2);
        let zero = time(9, rate);
        let meter = MusicalTimeSignature::new(7, 8).unwrap();
        let basis = MusicalTimeReference::new(zero, duration)
            .unwrap()
            .with_time_signature(Some(meter));
        let changes = [
            MusicalTempoChange::new(time(13, 2 * rate), time(3, 4)).unwrap(),
            MusicalTempoChange::new(time(27, 4 * rate), time(1, 4)).unwrap(),
            MusicalTempoChange::new(time(12, rate), time(3, 4)).unwrap(),
        ];
        let timeline = MusicalTimeline::with_tempo_changes(basis, changes.into()).unwrap();
        let prepared = timeline.prepare(AudioSampleRate::new(rate as u32).unwrap()).unwrap();

        let before = prepared.reference_at(6);
        // Before the two changes the 120 BPM segment extrapolates to beat zero
        // at 67/6 samples. The actual authored beat zero is still at sample 9.
        assert_eq!(before.quarter_note_zero(), time(67, 6 * rate));
        assert_eq!(before.quarter_note_duration(), duration);
        let after = prepared.reference_at(7);
        assert_eq!(after.quarter_note_zero(), zero);
        assert_eq!(after.quarter_note_duration(), time(1, 4));
        assert_eq!(prepared.reference_at(11), after);
        let later = prepared.reference_at(12);
        assert_eq!(later.quarter_note_zero(), time(3, rate));
        assert_eq!(later.quarter_note_duration(), time(3, 4));
        assert_eq!(later.time_signature(), Some(meter));
        assert_eq!(
            prepared.changes_inside(5..13),
            [
                SampleMusicalChange { sample: 7, reference: after },
                SampleMusicalChange { sample: 12, reference: later },
            ]
        );
        assert!(prepared.changes_inside(7..12).is_empty());
        assert!(prepared.changes_inside(7..7).is_empty());
        assert_eq!(prepared.maximum_interior_changes(1), 0);
        assert_eq!(prepared.maximum_interior_changes(6), 1);
        assert_eq!(prepared.maximum_interior_changes(7), 2);

        let encoded = serde_json::to_value(&prepared).unwrap();
        let decoded = serde_json::from_value::<PreparedMusicalTimeline>(encoded.clone()).unwrap();
        assert_eq!(decoded, prepared);
        assert!(!decoded.shares_preparation_with(&prepared));
        assert!(prepared.clone().shares_preparation_with(&prepared));
        let mut invalid = encoded;
        invalid["changes"].as_array_mut().unwrap().swap(0, 1);
        assert!(serde_json::from_value::<PreparedMusicalTimeline>(invalid).is_err());

        let other_rate = timeline.prepare(AudioSampleRate::new(44_100).unwrap()).unwrap();
        let offsets: Vec<_> = other_rate.changes_inside(0..13).iter().map(|c| c.sample).collect();
        assert_eq!(offsets, [6, 7, 12]);
        assert_eq!(other_rate.reference_at(7), after);
    }

    #[test]
    fn constant_json_is_compatible_and_changes_round_trip_in_order() {
        let reference = MusicalTimeReference::new(time(-7, 3), time(3, 4)).unwrap();
        let constant = MusicalTimeline::from(reference);
        let old = serde_json::to_value(reference).unwrap();
        assert_eq!(serde_json::to_value(&constant).unwrap(), old);
        let restored = serde_json::from_value::<MusicalTimeline>(old).unwrap();
        assert_eq!(restored.constant_reference(), Some(reference));

        let changes = [
            MusicalTempoChange::new(time(-11, 4), time(1, 2)).unwrap(),
            MusicalTempoChange::new(time(2, 1), time(2, 3)).unwrap(),
        ];
        let timeline = MusicalTimeline::with_tempo_changes(reference, changes.into()).unwrap();
        let serialized = serde_json::to_value(&timeline).unwrap();
        assert_eq!(
            serde_json::from_value::<MusicalTimeline>(serialized.clone()).unwrap(),
            timeline
        );
        let mut invalid = serialized;
        invalid["tempo_changes"].as_array_mut().unwrap().swap(0, 1);
        assert!(serde_json::from_value::<MusicalTimeline>(invalid).is_err());
        assert_eq!(
            MusicalTimeline::with_tempo_changes(reference, [changes[0]; 2].into()),
            Err(MusicalTimelineError::ChangeOrder { index: 1 })
        );
        assert!(MusicalTempoChange::new(time(1, 1), TimelineTime::ZERO).is_err());
    }

    #[test]
    fn reanchor_reduces_wide_intermediates_before_checking_the_exact_result() {
        let boundary = time(i64::MAX - 1, 1);
        let old = MusicalTimeReference::new(time(i64::MIN + 2, 1), time(2, 1)).unwrap();
        let next = reanchor(old, boundary, TimelineTime::ONE).unwrap();
        assert_eq!(next.quarter_note_zero(), TimelineTime::ZERO);
        assert_eq!(next.quarter_note_duration(), TimelineTime::ONE);
        assert_eq!(
            reanchor(old, boundary, time(4, 1)),
            Err(TimelineTimeError::Overflow)
        );
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;

    fn time(numerator: i64, denominator: i64) -> TimelineTime {
        TimelineTime::new(numerator, denominator).unwrap()
    }

    #[test]
    fn meter_and_tempo_share_exact_boundaries_before_sample_coalescing() {
        let basis = MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::ONE)
            .unwrap()
            .with_time_signature(Some(MusicalTimeSignature::new(4, 4).unwrap()));
        let signature =
            |numerator, denominator| MusicalTimeSignature::new(numerator, denominator).unwrap();
        let changes = vec![
            MusicalMeterChange { time: time(-1, 2), signature: signature(7, 8) },
            MusicalMeterChange { time: time(9, 8), signature: signature(3, 4) },
            MusicalMeterChange { time: time(5, 4), signature: signature(5, 8) },
        ];
        let timeline = MusicalTimeline::with_tempo_changes(
            basis,
            vec![MusicalTempoChange::new(time(9, 8), time(1, 2)).unwrap()].into(),
        )
        .unwrap()
        .with_meter_changes(changes.clone().into())
        .unwrap();
        assert!(timeline.constant_reference().is_none());
        assert_eq!(
            serde_json::from_value::<MusicalTimeline>(serde_json::to_value(&timeline).unwrap())
                .unwrap(),
            timeline,
        );
        let rate = AudioSampleRate::new(4).unwrap();
        let prepared = timeline.prepare(rate).unwrap();
        assert_eq!(
            prepared.changes().iter().map(|step| step.sample).collect::<Vec<_>>(),
            [-2, 5]
        );
        assert_eq!(prepared.reference_at(-3), basis);
        assert_eq!(
            prepared.reference_at(4).bar_anchor(),
            Some(MusicalBarAnchor { quarter_note: time(-1, 2), number: 0 })
        );
        let after = prepared.reference_at(5);
        assert_eq!(after.quarter_note_duration(), time(1, 2));
        assert_eq!(after.quarter_note_zero(), time(9, 16));
        assert_eq!(after.time_signature(), Some(signature(5, 8)));
        assert_eq!(
            after.bar_anchor(),
            Some(MusicalBarAnchor { quarter_note: time(11, 8), number: 2 })
        );
        assert_eq!(
            serde_json::from_value::<PreparedMusicalTimeline>(
                serde_json::to_value(&prepared).unwrap(),
            )
            .unwrap(),
            prepared,
        );
        assert!(matches!(
            timeline.with_meter_changes(vec![changes[0], changes[0]].into()),
            Err(MusicalTimelineError::MeterChangeOrder { index: 1 }),
        ));
    }

    #[test]
    fn first_meter_creates_bar_zero_and_an_exact_boundary_preserves_the_bar_number() {
        let basis = MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap();
        let meter = MusicalTimeSignature::new(3, 4).unwrap();
        let prepared = MusicalTimeline::from(basis)
            .with_meter_changes(
                vec![
                    MusicalMeterChange { time: time(1, 4), signature: meter },
                    MusicalMeterChange {
                        time: time(13, 4),
                        signature: MusicalTimeSignature::new(7, 8).unwrap(),
                    },
                ]
                .into(),
            )
            .unwrap()
            .prepare(AudioSampleRate::new(4).unwrap())
            .unwrap();
        assert_eq!(prepared.reference_at(0).bar_anchor(), None);
        assert_eq!(
            prepared.reference_at(1).bar_anchor(),
            Some(MusicalBarAnchor { quarter_note: time(1, 4), number: 0 })
        );
        assert_eq!(
            prepared.reference_at(13).bar_anchor(),
            Some(MusicalBarAnchor { quarter_note: time(13, 4), number: 1 })
        );
    }
}
