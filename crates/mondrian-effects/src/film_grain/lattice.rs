//! Shared frame constants and independent axis coordinates for the scalar
//! kernel and the device. No image samples or per-pixel random fields cross
//! the device boundary.

use super::*;

const HEADER_WORDS: usize = 32;

#[derive(Clone, Copy)]
pub(super) struct Axis {
    index: u32,
    phase: f32,
}

pub(super) struct FilmGrainLattice {
    scale_x: [f32; 3],
    scale_y: [f32; 3],
    softness: f32,
    current: [u32; 3],
    next: [u32; 3],
    weight: f32,
    norm: f32,
    monochrome: bool,
    pub(super) amplitude: [f32; 3],
    pub(super) tint: [f32; 3],
}

impl FilmGrainLattice {
    /// `base = (1 + grain_size) * size_gain`; `a = 0.25 + 0.75 * aspect_ratio`;
    /// `f_c = monochrome ? 1 : 0.5 + 0.5 * ch_size[c]`;
    /// `sx_c = base * a * f_c`; `sy_c = base * f_c / a`;
    /// `salt_eff[c] = base_salt[c].wrapping_add(pattern_salt)`.
    /// `none` takes the exact neutral fast path: `size_gain == 1` is not
    /// multiplied and `pattern_salt == 0` is not added.
    #[cfg(test)]
    pub(super) fn for_grade(grade: &FilmGrainGrade) -> Self {
        Self::for_grid(grade, [1.0; 2])
    }

    pub(super) fn for_grid(grade: &FilmGrainGrade, extent: [f32; 2]) -> Self {
        let p = &grade.parameters;
        let preset = grade.preset;
        let profile = preset.profile();
        let base = if preset == FilmGrainPreset::None {
            1.0 + p.grain_size
        } else {
            (1.0 + p.grain_size) * profile.size_gain
        };
        let aspect = 0.25 + 0.75 * p.aspect_ratio;
        let channel_sizes = if p.monochrome {
            [1.0_f32; 3]
        } else {
            [
                0.5 + 0.5 * p.red_size,
                0.5 + 0.5 * p.green_size,
                0.5 + 0.5 * p.blue_size,
            ]
        };
        let mut scale_x = [0.0_f32; 3];
        let mut scale_y = [0.0_f32; 3];
        for channel in 0..3 {
            let factor = channel_sizes[channel];
            scale_x[channel] = base * aspect * factor;
            scale_y[channel] = base * factor / aspect;
        }
        if let SourceMatch::Bound { mix, native, period, .. } = grade.source_match
            && !native.contains(&0)
        {
            // At neutral size the manual period is 2 px. Retain authored
            // aspect, preset and channel trims on the measured baseline.
            for c in 0..3 {
                let ratio = |axis: usize| 0.5 * period[c] * extent[axis] / native[axis] as f32;
                scale_x[c] *= (1.0 - mix) + mix * ratio(0);
                scale_y[c] *= (1.0 - mix) + mix * ratio(1);
            }
        }
        let base_salts = if p.monochrome {
            [NOISE_SALT_LUMINANCE; 3]
        } else {
            [NOISE_SALT_RED, NOISE_SALT_GREEN, NOISE_SALT_BLUE]
        };
        let salt = if preset == FilmGrainPreset::None {
            base_salts
        } else {
            base_salts.map(|salt| salt.wrapping_add(profile.pattern_salt))
        };
        let w = grade.blend_weight;
        let inverse = 1.0 - w;
        let intensity = if preset == FilmGrainPreset::None {
            p.intensity
        } else {
            p.intensity * profile.intensity_gain
        };
        let strengths = [p.red_strength, p.green_strength, p.blue_strength];
        let amplitude = std::array::from_fn(|c| {
            let gain = if p.monochrome {
                1.0
            } else if preset == FilmGrainPreset::None {
                strengths[c]
            } else {
                strengths[c] * profile.strength_gain[c]
            };
            let depth = if let SourceMatch::Bound { mix, rms, .. } = grade.source_match {
                let measured = source_match::amplitude(scale_x[c], scale_y[c], p.softness, rms[c]);
                FILM_GRAIN_DEPTH * (1.0 - mix) + mix * measured
            } else {
                FILM_GRAIN_DEPTH
            };
            depth * intensity * gain
        });
        let mean = (p.tint_color[0] + p.tint_color[1] + p.tint_color[2]) / 3.0;
        Self {
            scale_x,
            scale_y,
            softness: p.softness,
            monochrome: p.monochrome,
            current: salt.map(|s| noise_hash(grade.seed, grade.sample_index as u32, s)),
            next: salt.map(|s| noise_hash(grade.seed, grade.next_sample_index as u32, s)),
            weight: w,
            norm: (inverse * inverse + w * w).sqrt(),
            amplitude,
            tint: p.tint_color.map(|v| (p.tint_amount / 100.0) * (3.0 * (v - mean))),
        }
    }

    fn axis(&self, position: f32, scale: f32) -> Axis {
        let q = position / scale;
        let cell = q.floor();
        Axis {
            index: (cell as i64) as u32,
            phase: lattice_phase(q - cell, self.softness),
        }
    }

    pub(super) fn row(&self, y: f32) -> [Axis; 3] {
        if self.monochrome {
            [self.axis(y, self.scale_y[0]); 3]
        } else {
            self.scale_y.map(|s| self.axis(y, s))
        }
    }

    pub(super) fn fields(&self, x: f32, row: [Axis; 3]) -> [f32; 3] {
        let field = |c: usize| {
            let column = self.axis(x, self.scale_x[c]);
            let now = sample(column, row[c], self.current[c]);
            if self.weight == 0.0 {
                return now;
            }
            let next = sample(column, row[c], self.next[c]);
            ((1.0 - self.weight) * now + self.weight * next) / self.norm
        };
        if self.monochrome {
            [field(0); 3]
        } else {
            std::array::from_fn(field)
        }
    }
}

/// Interpolation phase `phi(t)`; `s = softness / 10` ranges from linear (`0`)
/// to quintic smootherstep (`10`), always keeping one lattice cell of support.
pub(super) fn lattice_phase(t: f32, softness: f32) -> f32 {
    let s = softness / 10.0;
    let quintic = t * t * t * (t * (6.0 * t - 15.0) + 10.0);
    (1.0 - s) * t + s * quintic
}

fn sample(x: Axis, y: Axis, salt: u32) -> f32 {
    let Axis { index: ix, phase: fx } = x;
    let Axis { index: iy, phase: fy } = y;
    let ix_next = ix.wrapping_add(1);
    let iy_next = iy.wrapping_add(1);
    let v00 = noise_sample(ix, iy, salt);
    let v10 = noise_sample(ix_next, iy, salt);
    let v01 = noise_sample(ix, iy_next, salt);
    let v11 = noise_sample(ix_next, iy_next, salt);
    let top = v00 + (v10 - v00) * fx;
    let bottom = v01 + (v11 - v01) * fx;
    top + (bottom - top) * fy
}

impl FilmGrainGrade {
    /// Number of signed four-corner evaluations per visible pixel.
    #[must_use]
    pub fn lattice_samples(&self) -> u32 {
        self.field_count() * (1 + u32::from(self.blend_weight != 0.0))
    }

    fn field_count(&self) -> u32 {
        if self.parameters.monochrome {
            1
        } else {
            3
        }
    }

    /// Exact device payload including one index/phase pair per field and axis position.
    #[must_use]
    pub fn gpu_upload_bytes(&self, width: u32, height: u32) -> u64 {
        HEADER_WORDS as u64 * 4
            + 8 * u64::from(self.field_count()) * (u64::from(width) + u64::from(height))
    }

    /// Frozen controls followed by column-major and row-major axis tables.
    /// Indexing in integer texture coordinates avoids large-coordinate device
    /// division errors even when the effective lattice period is subpixel.
    #[must_use]
    pub fn gpu_words(&self, width: u32, height: u32, origin: [i32; 2]) -> Vec<u32> {
        let p = self.parameters();
        let lattice = FilmGrainLattice::for_grid(self, [width as f32, height as f32]);
        let mode = u32::from(p.blend_mode.as_u8());
        let mut words = Vec::with_capacity((self.gpu_upload_bytes(width, height) / 4) as usize);
        words.extend([
            self.field_count(),
            mode,
            lattice.weight.to_bits(),
            lattice.norm.to_bits(),
            p.midpoint.to_bits(),
            p.saturation.to_bits(),
            p.shadows.to_bits(),
            p.midtones.to_bits(),
            p.highlights.to_bits(),
        ]);
        for (c, balance) in p.channel_balances().into_iter().enumerate() {
            words.extend([
                lattice.current[c],
                lattice.next[c],
                lattice.amplitude[c].to_bits(),
                lattice.tint[c].to_bits(),
            ]);
            words.extend(balance.map(f32::to_bits));
        }
        words.resize(HEADER_WORDS, 0);
        for (length, scales, start) in [
            (width, lattice.scale_x, origin[0]),
            (height, lattice.scale_y, origin[1]),
        ] {
            for position in 0..length {
                for &scale in &scales[..self.field_count() as usize] {
                    let point = lattice.axis(start as f32 + position as f32 + 0.5, scale);
                    words.extend([point.index, point.phase.to_bits()]);
                }
            }
        }
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matched_period_is_projected_per_axis_and_uses_the_same_device_table() {
        let grade = FilmGrainGrade {
            source_match: SourceMatch::Bound {
                mix: 1.0,
                native: [256, 128],
                rms: [0.01, 0.02, 0.03],
                period: [2.0, 3.0, 4.0],
            },
            ..Default::default()
        };
        let lattice = FilmGrainLattice::for_grid(&grade, [128.0, 32.0]);
        assert_eq!(lattice.scale_x, [1.0, 1.5, 2.0]);
        assert_eq!(lattice.scale_y, [0.5, 0.75, 1.0]);
        let words = grade.gpu_words(128, 32, [0, 0]);
        assert_eq!(words[HEADER_WORDS + 9 * 6], 9);
        assert_eq!(words[HEADER_WORDS + 128 * 6 + 9 * 6], 19);
        let mut pixels = vec![[0.51, 0.49, 0.52, 1.0]; 128 * 32];
        let mut roi = pixels[..6].to_vec();
        film_grain_frame_f32(&mut pixels, 128, 32, &grade).unwrap();
        let region = crate::adjustment::EffectRasterRegion::new(128, 32, 20, 10, 3, 2);
        assert!(apply_film_grain_f32_region_controlled(
            &mut roi,
            region,
            grade,
            &mut || Ok::<_, ()>(())
        )
        .unwrap());
        assert_eq!(roi[..3], pixels[10 * 128 + 20..10 * 128 + 23]);
        assert_eq!(roi[3..], pixels[11 * 128 + 20..11 * 128 + 23]);
    }

    #[test]
    fn film_grain_packet_uses_frozen_negative_time_and_absolute_f32_cell_coordinates() {
        let grade = FilmGrainGrade::new(
            FilmGrainParameters {
                grain_size: 0.137,
                red_size: 0.35,
                aspect_ratio: 0.071,
                softness: 7.125,
                random_seed: 927.625,
                animation_smoothly: 0.75,
                ..Default::default()
            },
            -2.25,
        )
        .unwrap();
        let words = grade.gpu_words(8192, 17, [-4, -7]);
        assert_eq!(words[0], 3);
        assert_eq!(words[9], noise_hash(928, (-3i32) as u32, NOISE_SALT_RED));
        assert_eq!(words[10], noise_hash(928, (-2i32) as u32, NOISE_SALT_RED));
        assert_eq!(f32::from_bits(words[2]), 0.5625);
        let scale = (1.0_f32 + 0.137) * (0.25 + 0.75 * 0.071) * (0.5 + 0.5 * 0.35);
        for x in [0, 1, 3, 4, 4095, 8191] {
            let q = (-4. + x as f32 + 0.5) / scale;
            let offset = HEADER_WORDS + 6 * x;
            assert_eq!(words[offset], q.floor() as i32 as u32);
            assert_eq!(
                words[offset + 1],
                lattice_phase(q - q.floor(), 7.125).to_bits()
            );
        }
        assert_eq!(words.len() * 4, 128 + 24 * (8192 + 17));
        assert_eq!(grade.gpu_upload_bytes(4096, 2160), 150_272);
        let mono = FilmGrainGrade::new(
            FilmGrainParameters { monochrome: true, ..*grade.parameters() },
            -2.25,
        )
        .unwrap();
        assert_eq!(mono.gpu_upload_bytes(4096, 2160), 50_176);
        let words = mono.gpu_words(3, 8192, [0, 0]);
        assert_eq!(words.len() * 4, 128 + 8 * (3 + 8192));
        assert_eq!(
            words[9],
            noise_hash(928, (-3i32) as u32, NOISE_SALT_LUMINANCE)
        );
    }

    #[test]
    fn film_grain_split_rows_keep_absolute_coordinates_and_cancellation() {
        let grade = FilmGrainGrade::new(
            FilmGrainParameters { animation_smoothly: 0.75, ..Default::default() },
            15.5,
        )
        .unwrap();
        let mut pixels = vec![[0.65, -0.2, 1.3, 0.00001]; 4103 * 3];
        let mut expected = pixels.clone();
        film_grain_frame_f32(&mut expected, 4103, 3, &grade).unwrap();
        let mut calls = 0;
        let region = crate::adjustment::EffectRasterRegion::full_frame(4103, 3);
        let result =
            apply_film_grain_f32_region_controlled(&mut pixels, region, grade, &mut || {
                calls += 1;
                if calls == 3 {
                    Err("stop")
                } else {
                    Ok(())
                }
            });
        assert_eq!(result, Err("stop"));
        assert_eq!(pixels[..4096], expected[..4096]);
        assert_eq!(pixels[4096], [0.65, -0.2, 1.3, 0.00001]);
        pixels.fill([0.65, -0.2, 1.3, 0.00001]);
        assert_eq!(
            apply_film_grain_f32_region_controlled(
                &mut pixels,
                region,
                grade,
                &mut || Ok::<_, ()>(())
            ),
            Ok(true)
        );
        assert_eq!(pixels, expected);
    }
}
