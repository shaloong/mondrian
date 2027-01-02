use super::*;
use crate::data_plane::tests::plane;

fn grade(channel: IdChannel, preserve: bool, show: bool, radius: f32) -> MultiIdMatteGrade {
    let ids = MultiIdList::parse("wall, 0xA00000FF").unwrap().unwrap();
    MultiIdMatteGrade::new(IdMode::Object, &ids, channel, preserve, show, radius).unwrap()
}

#[test]
fn multi_id_list_is_bounded_canonical_and_distinguishes_numeric_names() {
    let list = |s: &str| MultiIdList::parse(s).unwrap().unwrap();
    assert_eq!(list("wall, 0xA00000FF"), list("a00000ff\r\n wall,wall"));
    assert_ne!(list("a00000ff"), list(r#""a00000ff""#));
    assert_eq!(list(r#""x,y", "a\"b", "雪""#).entries().len(), 3);
    assert_eq!(MultiIdList::parse("\t  \n"), Ok(None));
    for invalid in [
        "a,,b",
        "a,",
        ",a",
        "0x123",
        "0xzzzzzzzz",
        "\"",
        "\"a\"b",
        "\"\"",
        "a\0b",
    ] {
        assert_eq!(
            MultiIdList::parse(invalid),
            Err(MultiIdError::InvalidList),
            "{invalid:?}"
        );
    }
    for oversized in [
        "x".repeat(1025),
        " ".repeat(65537),
        (0..1025).map(|i| i.to_string()).collect::<Vec<_>>().join(","),
    ] {
        assert_eq!(MultiIdList::parse(&oversized), Err(MultiIdError::ListLimit));
    }
    let object = grade(IdChannel::Rgba, true, false, 0.);
    assert_eq!(object.plane().identity_bytes().count(), 34);
    assert_ne!(
        object.plane(),
        MultiIdMatteGrade::new(
            IdMode::Material,
            &list("wall, 0xA00000FF"),
            IdChannel::Rgba,
            true,
            false,
            0.
        )
        .unwrap()
        .plane()
    );
    assert!(!object.matches(&list("a00000ff")));
    for radius in [-20.01, 20.01, f32::NAN] {
        assert_eq!(
            MultiIdMatteGrade::new(
                IdMode::Object,
                &list("x"),
                IdChannel::Rgba,
                true,
                false,
                radius
            ),
            Err(MultiIdError::InvalidRadius)
        );
    }
}

#[test]
fn multi_id_matte_keeps_straight_coverage_once_and_writes_only_requested_channels() {
    let values = [
        [0.25, 0., 0., 1.],
        [0.5, 0., 0., 1.],
        [0.8, 0., 0., 1.],
        [0.7, 0., 0., 0.],
        [f32::NAN, 0., 0., 1.],
    ];
    let aux = plane(5, 1, &values);
    let primary = [2.5, -1., 0.7, 0.25];
    let mut pixels = [primary; 10];
    assert!(multi_id_matte_frame_f32(
        &mut pixels,
        10,
        1,
        aux,
        grade(IdChannel::Rgba, true, false, 0.)
    ));
    assert_eq!(pixels[..6], [primary; 6]);
    assert_eq!(pixels[6..], [[2.5, -1., 0.7, 0.]; 4]);
    for (c, lane) in [
        (IdChannel::Red, 0),
        (IdChannel::Green, 1),
        (IdChannel::Blue, 2),
    ] {
        let mut output = [primary; 5];
        assert!(multi_id_matte_frame_f32(
            &mut output,
            5,
            1,
            aux,
            grade(c, false, false, 0.)
        ));
        for (pixel, expected) in output.iter().zip([0., 1., 1., 0., 0.]) {
            let mut x = primary;
            x[lane] = expected;
            assert_eq!(*pixel, x);
        }
    }
    let mut output = [[0.; 4]; 5];
    assert!(multi_id_matte_frame_f32(
        &mut output,
        5,
        1,
        aux,
        grade(IdChannel::Blue, true, true, 0.)
    ));
    assert_eq!(output[2], [0.8, 0.8, 0.8, 1.]);
    assert_eq!(output[3], [0., 0., 0., 1.]);
}

#[test]
fn multi_id_matte_fractional_extrema_match_direct_oracle_across_tiles() {
    let (w, h) = (149usize, 137usize);
    let data = (0..w * h)
        .map(|i| [((i * 37 + i / w * 51) % 1003) as f32 / 1002., 0., 0., 1.])
        .collect::<Vec<_>>();
    let aux = plane(w as u32, h as u32, &data);
    for radius in [-20., -1.625, -0.125, 0.25, 5.75, 20.] {
        let g = grade(IdChannel::Rgba, true, true, radius);
        assert_eq!(g.required_input_halo_pixels(), radius.abs().ceil() as u32);
        assert!(g.scratch_bytes(4096, 2160) <= 86016);
        let mut actual = vec![[0.; 4]; w * h];
        assert!(multi_id_matte_frame_f32(
            &mut actual,
            w as u32,
            h as u32,
            aux,
            g
        ));
        let extrema = |p: usize, n: usize, sample: &dyn Fn(usize) -> f32| {
            let at = |r: usize| {
                (p.saturating_sub(r)..=(p + r).min(n - 1))
                    .map(sample)
                    .reduce(if radius > 0. {
                        f32::max as fn(f32, f32) -> f32
                    } else {
                        f32::min
                    })
                    .unwrap()
            };
            let r = radius.abs() as usize;
            let inner = at(r);
            inner + (at(r + 1) - inner) * radius.abs().fract()
        };
        let mut horizontal = vec![0.; w * h];
        for (i, hline) in horizontal.iter_mut().enumerate() {
            *hline = extrema(i % w, w, &|x| data[i / w * w + x][0]);
        }
        for (i, p) in actual.iter().enumerate() {
            let value = extrema(i / w, h, &|y| horizontal[y * w + i % w]);
            assert_eq!(*p, [value, value, value, 1.], "radius={radius}, index={i}");
        }
        let mut tile = [[0.; 4]; 121];
        let region = EffectRasterRegion::new(w as u32, h as u32, 119, 122, 11, 11);
        assert!(apply(&mut tile, region, aux, g, &mut || Ok::<_, ()>(())).unwrap());
        for (i, p) in tile.iter().enumerate() {
            assert_eq!(*p, actual[(i / 11 + 122) * w + 119 + i % 11]);
        }
    }
}

#[test]
fn multi_id_matte_cancels_in_horizontal_stage_before_first_write() {
    let g = grade(IdChannel::Rgba, true, false, 20.);
    let mut output = [[0.5; 4]; 80];
    let mut calls = 0;
    let result = apply(
        &mut output,
        EffectRasterRegion::full_frame(8, 10),
        plane(1, 1, &[[0.; 4]]),
        g,
        &mut || {
            calls += 1;
            if calls == 7 {
                Err("cancel")
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(result, Err("cancel"));
    assert_eq!(output, [[0.5; 4]; 80]);
}
