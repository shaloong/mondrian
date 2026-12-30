use super::*;
use crate::tracking::{
    motion::MotionRecord,
    planar::PlanarTracks,
    reframe::ReframeAnalysis,
    rolling::RollingMotion,
    trajectories::{PointSample, PointSeeds, PointTracks, TrackRequest},
    PointMatch,
};
use mondrian_core::TimelineTime;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

#[test]
fn frame_capacity_is_inclusive_and_pair_counts_exclude_the_origin() {
    let rows = json!(vec![7u8; MAX_TRACK_FRAMES]);
    let decoded: Box<[u8]> = frames(&rows).unwrap();
    assert_eq!(decoded.len(), MAX_TRACK_FRAMES);
    assert!(frames::<_, u8>(&json!([])).is_err());
    assert!(segments::<_, u8>(&json!([])).unwrap().is_empty());
    assert!(segments::<_, u8>(&rows).is_err());
    let pairs = json!(vec![0; MAX_TRACK_FRAMES - 1]);
    assert_eq!(
        segments::<_, u8>(&pairs).unwrap().len(),
        MAX_TRACK_FRAMES - 1
    );
}

#[test]
fn streams_stop_before_decoding_an_excess_element() {
    let mut input = String::from("[");
    input.push_str(&"1,".repeat(MAX_TRACK_FRAMES - 1));
    input.push_str("1]");
    let data: Box<[u8]> = frames(&mut serde_json::Deserializer::from_str(&input)).unwrap();
    assert_eq!(data.len(), MAX_TRACK_FRAMES);
    input.pop();
    // An incomplete extra object would otherwise cause a syntax or type error.
    input.push_str(",{");
    let error = frames::<_, u8>(&mut serde_json::Deserializer::from_str(&input)).unwrap_err();
    assert!(error.to_string().contains("exceeds its limit"), "{error}");
}

fn assert_count_error<T: DeserializeOwned>(value: &Value, count: usize) {
    // A known length must be checked before the first poison (null) row.
    let Err(error) = T::deserialize(value) else {
        panic!("accepted {count} entries")
    };
    assert!(
        error.to_string().contains(&format!("invalid length {count},")),
        "{error}"
    );
}

#[test]
fn each_motion_wire_bounds_rows_before_deserializing_them() {
    let over = MAX_TRACK_FRAMES + 1;
    let samples = json!({"samples":vec![Value::Null;over]});
    assert_count_error::<PointTracks>(&samples, over);
    assert_count_error::<PlanarTracks>(&samples, over);
    assert_count_error::<MotionRecord>(&json!({"targets": vec![Value::Null;over]}), over);
    assert_count_error::<ReframeAnalysis>(&samples, over);
    assert_count_error::<RollingMotion>(&json!({"times":vec![Value::Null;over]}), over);
    assert_count_error::<RollingMotion>(
        &json!({"segments":vec![Value::Null;MAX_TRACK_FRAMES]}),
        MAX_TRACK_FRAMES,
    );
}

#[test]
fn point_arrays_are_bounded_and_persisted_rasters_match_analysis_limits() {
    let over = MAX_POINTS + 1;
    assert_count_error::<PointSeeds>(&json!({"Positions":vec![Value::Null;over]}), over);
    assert_count_error::<PointSample>(&json!({"observations":vec![Value::Null;over]}), over);
    let positions: Vec<_> = (0..MAX_POINTS).map(|i| [i as f32 / MAX_POINTS as f32, 0.5]).collect();
    let request = TrackRequest {
        reference: 0,
        seeds: PointSeeds::Positions(positions.clone().into()),
        matching: Default::default(),
    };
    let sample = PointSample {
        time: TimelineTime::ZERO,
        observations: positions
            .into_iter()
            .map(|position| PointMatch::Tracked {
                position,
                confidence: 1.,
                round_trip_error_px: 0.,
            })
            .collect(),
    };
    let mut value = json!({"raster":[MIN_EDGE, MAX_TRACK_RASTER_DIMENSION],
        "request":request, "samples":[sample]});
    let tracks = PointTracks::deserialize(&value).unwrap();
    assert_eq!(tracks.raster(), [MIN_EDGE, MAX_TRACK_RASTER_DIMENSION]);
    for raster in [
        [MIN_EDGE - 1, MIN_EDGE],
        [MIN_EDGE, MAX_TRACK_RASTER_DIMENSION + 1],
    ] {
        value["raster"] = json!(raster);
        assert!(PointTracks::deserialize(&value).is_err());
    }
}

#[test]
fn rolling_residuals_enforce_both_wire_limit_and_selected_grid() {
    let cells = |n| json!({"segments":[{"measured":{"local":vec![Value::Null;n]}}]});
    assert_count_error::<RollingMotion>(&cells(49), 49);
    let mut wire = json!({
        "detailed": true, "raster":[128,96],
        "times":[TimelineTime::ZERO, TimelineTime::new(1,25).unwrap()],
        "segments":[{"measured":{
            "center":[0.,0.],"linear":[0.,0.],"confidence":1.0,
            "support":4,"matched":4,"local":vec![[0i16;3];48],
        }}],
    });
    assert!(RollingMotion::deserialize(&wire).is_ok());
    wire["detailed"] = json!(false);
    assert!(RollingMotion::deserialize(&wire).is_err());
    wire["segments"][0]["measured"]["local"] = json!(vec![[0i16; 3]; 20]);
    assert!(RollingMotion::deserialize(&wire).is_ok());
}
