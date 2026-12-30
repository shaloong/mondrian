//! Property schemas and graph factories for film.

use super::*;

pub(super) static VIGNETTE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "intensity",
            "暗角",
            "暗角强度",
            PropertyValue::Float(0.35),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "feather",
            "暗角",
            "暗角羽化",
            PropertyValue::Float(0.6),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        // FLM-04 controlled dialect. All five are part of the fresh
        // builtin schema, so a freshly created node always selects the
        // controlled path even though its legacy values still have
        // descriptor defaults for old-project compatibility.
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "暗角",
            "数量",
            PropertyValue::Float(100.0),
            Some(-1000.0),
            Some(1000.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "angle_of_view",
            "暗角",
            "视角",
            PropertyValue::Float(45.0),
            Some(0.0),
            Some(120.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "center_x",
            "暗角",
            "中心 X",
            PropertyValue::Float(128.0),
            Some(0.0),
            Some(256.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "center_y",
            "暗角",
            "中心 Y",
            PropertyValue::Float(128.0),
            Some(0.0),
            Some(256.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "pin_highlights",
            "暗角",
            "固定高光",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let intensity_id = builtin_parameter_id(effect_type, "intensity");
        let feather_id = builtin_parameter_id(effect_type, "feather");
        Arc::new(move |effect, context, graph| {
            if let Some(grade) = crate::vignette::controlled_grade_if_present(effect, context.time)
                .map_err(|reason| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason,
                })?
            {
                if grade.is_identity() {
                    return Ok(());
                }
                let prepared = match context.frame_context {
                    Some(frame_context) => {
                        let geometry = frame_context.project_geometry();
                        crate::VignettePrepared::new(grade, geometry.width(), geometry.height())
                            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: error.to_string(),
                            })?
                    }
                    None => crate::VignettePrepared::deferred(grade),
                };
                graph.append_unary(EffectRenderOp::VignetteControlled { grade: prepared });
                return Ok(());
            }
            let intensity = effect.evaluate_f32_parameter(&intensity_id, context.time, 0.0);
            let feather = effect.evaluate_f32_parameter(&feather_id, context.time, 0.65);
            if intensity.abs() > 1.0e-4 {
                graph.append_unary(EffectRenderOp::Vignette { intensity, feather });
            }
            Ok(())
        })
    }),
};

pub(super) static CHROMATIC_ABERRATION: Builtin = Builtin {
    define: |properties, effect_type| {
        // Legacy amount stays first and its descriptor is unchanged: old
        // amount-only bags keep the frozen legacy render path and schema.
        // In a fresh bag it is stored but inert and hidden by the v2
        // inspector filter.
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "色差",
            "色差强度",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        // Fresh additive v2: seven effective controls + one alias/aggregate
        // workbook row. `position` is the single canonical centre; its two
        // components are the X/Y sliders and the workbook's `位置` row is
        // the same value. There are deliberately no separate
        // `x_position`/`y_position` properties and no third centre.
        define_builtin_property(
            properties,
            effect_type,
            "position",
            "棱镜模糊",
            "位置",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::PRISM_BLUR_DEFAULT_POSITION[0],
                crate::PRISM_BLUR_DEFAULT_POSITION[1],
            )),
            Some(0.0),
            Some(f64::from(crate::PRISM_BLUR_MAX_POSITION)),
            Some(0.001),
        );
        for (parameter, label, default, maximum, step) in [
            (
                "blur_strength",
                "模糊强度",
                crate::PRISM_BLUR_DEFAULT_BLUR_STRENGTH,
                crate::PRISM_BLUR_MAX_BLUR_STRENGTH,
                0.01,
            ),
            (
                "aberration_distance",
                "像差距离",
                crate::PRISM_BLUR_DEFAULT_ABERRATION_DISTANCE,
                crate::PRISM_BLUR_MAX_ABERRATION_DISTANCE,
                0.001,
            ),
            (
                "aberration_strength",
                "像差强度",
                crate::PRISM_BLUR_DEFAULT_ABERRATION_STRENGTH,
                crate::PRISM_BLUR_MAX_ABERRATION_STRENGTH,
                0.01,
            ),
            (
                "vignette_size",
                "暗角大小",
                crate::PRISM_BLUR_DEFAULT_VIGNETTE_SIZE,
                crate::PRISM_BLUR_MAX_VIGNETTE_SIZE,
                0.01,
            ),
            (
                "vignette_sharpness",
                "暗角锐度",
                crate::PRISM_BLUR_DEFAULT_VIGNETTE_SHARPNESS,
                crate::PRISM_BLUR_MAX_VIGNETTE_SHARPNESS,
                0.05,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                "棱镜模糊",
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
    },
    factory: Factory::Frame(|effect_type| {
        let amount_id = builtin_parameter_id(effect_type, "amount");
        Arc::new(move |effect, context, graph| {
            match crate::prism_blur::prism_blur_grade_from_node(effect, context.time) {
                Ok(Some(grade)) => {
                    // Fresh additive v2: a validated grade emits the new op
                    // unless it is exactly neutral. Never fall back to the
                    // legacy amount path; the old amount is inert here.
                    if !grade.is_identity() {
                        graph.append_unary(EffectRenderOp::PrismBlur { grade });
                    }
                    Ok(())
                }
                Ok(None) => {
                    // Frozen legacy amount-only dialect: unchanged path.
                    let amount = effect.evaluate_f32_parameter(&amount_id, context.time, 0.0);
                    if amount.abs() > 1.0e-4 {
                        graph.append_unary(EffectRenderOp::ChromaticAberration { amount });
                    }
                    Ok(())
                }
                Err(error) => Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                }),
            }
        })
    }),
};

pub(super) static GRAIN: Builtin = Builtin {
    define: |properties, effect_type| {
        // FLM-01 additive v2: the frozen legacy `amount`/`size` rows stay
        // first and inert; the 31 Stage-A/B controls follow in workbook
        // order under the existing 颗粒 group, including the nine RGB
        // tonal-balance weights between midpoint and the animation rows.
        // The 11 Stage C matte/mask controls are appended after random_seed
        // and the 7 Stage D preset/viewer-preview controls after
        // matte_size. A fresh bag carries all 51 descriptors; legacy bags
        // are never backfilled and preserved 33-property Stage-A/B and
        // 44-property Stage-C bags stay valid.
        *properties = legacy_grain_properties();
        const GROUP: &str = "颗粒";
        const PREVIEW_GROUP: &str = "颗粒预览区域";
        let defaults = crate::FilmGrainParameters::default();
        for (parameter, label, default, maximum, step) in [
            (
                "intensity",
                "强度",
                defaults.intensity,
                crate::FILM_GRAIN_MAX_INTENSITY,
                1.0,
            ),
            (
                "grain_size",
                "颗粒大小",
                defaults.grain_size,
                crate::FILM_GRAIN_MAX_GRAIN_SIZE,
                0.05,
            ),
            (
                "softness",
                "柔和度",
                defaults.softness,
                crate::FILM_GRAIN_MAX_SOFTNESS,
                0.05,
            ),
            (
                "aspect_ratio",
                "长宽比",
                defaults.aspect_ratio,
                crate::FILM_GRAIN_MAX_ASPECT_RATIO,
                0.05,
            ),
            (
                "red_strength",
                "红色强度",
                defaults.red_strength,
                crate::FILM_GRAIN_MAX_CHANNEL_STRENGTH,
                0.01,
            ),
            (
                "green_strength",
                "绿色强度",
                defaults.green_strength,
                crate::FILM_GRAIN_MAX_CHANNEL_STRENGTH,
                0.01,
            ),
            (
                "blue_strength",
                "蓝色强度",
                defaults.blue_strength,
                crate::FILM_GRAIN_MAX_CHANNEL_STRENGTH,
                0.01,
            ),
            (
                "red_size",
                "红色大小",
                defaults.red_size,
                crate::FILM_GRAIN_MAX_CHANNEL_SIZE,
                0.01,
            ),
            (
                "green_size",
                "绿色大小",
                defaults.green_size,
                crate::FILM_GRAIN_MAX_CHANNEL_SIZE,
                0.01,
            ),
            (
                "blue_size",
                "蓝色大小",
                defaults.blue_size,
                crate::FILM_GRAIN_MAX_CHANNEL_SIZE,
                0.01,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        // AE documents Monochromatic as a checkbox: a Bool with no numeric
        // contract. It is validated by value type and is animatable like
        // the other builtin Bool properties.
        define_builtin_property(
            properties,
            effect_type,
            "monochrome",
            GROUP,
            "单色",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        for (parameter, label, default, maximum, step) in [
            (
                "saturation",
                "饱和度",
                defaults.saturation,
                crate::FILM_GRAIN_MAX_SATURATION,
                0.01,
            ),
            (
                "tint_amount",
                "色调量",
                defaults.tint_amount,
                crate::FILM_GRAIN_MAX_TINT_AMOUNT,
                1.0,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        // The stored value is a Color (RGBA); the formula uses RGB only.
        // The descriptor's hard 0..1 range covers each channel, so the
        // builder validates the stored alpha against the same range too.
        define_builtin_property(
            properties,
            effect_type,
            "tint_color",
            GROUP,
            "色调颜色",
            PropertyValue::Color(Color {
                r: crate::FILM_GRAIN_DEFAULT_TINT_COLOR[0],
                g: crate::FILM_GRAIN_DEFAULT_TINT_COLOR[1],
                b: crate::FILM_GRAIN_DEFAULT_TINT_COLOR[2],
                a: 1.0,
            }),
            Some(0.0),
            Some(f64::from(crate::FILM_GRAIN_MAX_TINT_COLOR)),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend_mode",
            GROUP,
            "混合模式",
            crate::FilmGrainBlendMode::DEFAULT.as_key(),
            crate::FilmGrainBlendMode::ALL
                .into_iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.caption(),
                        format!("builtin.grain.blend_mode.{key}"),
                    )
                })
                .collect(),
        );
        for (parameter, label, default, maximum, step) in [
            (
                "shadows",
                "阴影",
                defaults.shadows,
                crate::FILM_GRAIN_MAX_TONE_WEIGHT,
                0.01,
            ),
            (
                "midtones",
                "中间调",
                defaults.midtones,
                crate::FILM_GRAIN_MAX_TONE_WEIGHT,
                0.01,
            ),
            (
                "highlights",
                "高光",
                defaults.highlights,
                crate::FILM_GRAIN_MAX_TONE_WEIGHT,
                0.01,
            ),
            (
                "midpoint",
                "中点",
                defaults.midpoint,
                crate::FILM_GRAIN_MAX_MIDPOINT,
                0.01,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        // Stage B: nine per-channel RGB tonal-balance weights, in workbook
        // order (`red`, `green`, `blue` × shadows/midtones/highlights).
        for (parameter, label, default, maximum, step) in [
            (
                "red_shadows",
                "红色阴影",
                defaults.red_shadows,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "red_midtones",
                "红色中间调",
                defaults.red_midtones,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "red_highlights",
                "红色高光",
                defaults.red_highlights,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "green_shadows",
                "绿色阴影",
                defaults.green_shadows,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "green_midtones",
                "绿色中间调",
                defaults.green_midtones,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "green_highlights",
                "绿色高光",
                defaults.green_highlights,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "blue_shadows",
                "蓝色阴影",
                defaults.blue_shadows,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "blue_midtones",
                "蓝色中间调",
                defaults.blue_midtones,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
            (
                "blue_highlights",
                "蓝色高光",
                defaults.blue_highlights,
                crate::FILM_GRAIN_MAX_CHANNEL_BALANCE,
                0.01,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        for (parameter, label, default, maximum, step) in [
            (
                "animation_speed",
                "动画速度",
                defaults.animation_speed,
                crate::FILM_GRAIN_MAX_ANIMATION_SPEED,
                0.01,
            ),
            (
                "animation_smoothly",
                "帧间平滑度",
                defaults.animation_smoothly,
                crate::FILM_GRAIN_MAX_ANIMATION_SMOOTHLY,
                0.01,
            ),
            (
                "random_seed",
                "随机种子",
                defaults.random_seed,
                crate::FILM_GRAIN_MAX_RANDOM_SEED,
                1.0,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(maximum)),
                Some(step),
            );
        }
        // FLM-01 Stage C: the matte/mask protection block, appended after
        // random_seed in workbook/host order and kept under the existing
        // 颗粒 group. Fresh nodes store all 44 descriptors; their defaults
        // (blend_amount = 0) remain inert.
        let stage_c = crate::FilmGrainStageC::default();
        define_builtin_property(
            properties,
            effect_type,
            "blend_amount",
            GROUP,
            "数量",
            PropertyValue::Float(stage_c.blend_amount),
            Some(0.0),
            Some(f64::from(crate::FILM_GRAIN_MAX_BLEND_AMOUNT)),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "matte_combination",
            GROUP,
            "结合匹配和蒙版使用",
            crate::FilmGrainMatteCombination::DEFAULT.as_key(),
            crate::FilmGrainMatteCombination::ALL
                .into_iter()
                .map(|mode| {
                    let key = mode.as_key();
                    ParameterEnumOption::new(
                        key,
                        mode.caption(),
                        format!("builtin.grain.matte_combination.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "matte_blur",
            GROUP,
            "模糊遮罩",
            PropertyValue::Float(stage_c.matte_blur),
            Some(0.0),
            Some(f64::from(crate::FILM_GRAIN_MAX_MATTE_BLUR)),
            Some(0.01),
        );
        let match_mode_captions = [
            "关闭",
            "RGB",
            "色相",
            "色度",
            "亮度",
            "红色通道",
            "绿色通道",
            "蓝色通道",
        ];
        define_builtin_enum_property(
            properties,
            effect_type,
            "match_mode",
            GROUP,
            "匹配颜色使用",
            crate::GrainColorMatchMode::Rgb.key(),
            crate::GrainColorMatchMode::ALL
                .into_iter()
                .enumerate()
                .map(|(index, mode)| {
                    let key = mode.key();
                    ParameterEnumOption::new(
                        key,
                        match_mode_captions[index],
                        format!("builtin.grain.match_mode.{key}"),
                    )
                })
                .collect(),
        );
        // Like tint_color, match_color is stored RGBA; the matching formula
        // uses RGB only and validates the ignored alpha against 0..1 too.
        let match_color = stage_c.match_color;
        define_builtin_property(
            properties,
            effect_type,
            "match_color",
            GROUP,
            "匹配颜色",
            PropertyValue::Color(Color {
                r: match_color[0],
                g: match_color[1],
                b: match_color[2],
                a: 1.0,
            }),
            Some(0.0),
            Some(f64::from(crate::FILM_GRAIN_MAX_MATCH_COLOR)),
            Some(0.01),
        );
        for (parameter, label, default) in [
            ("match_tolerance", "匹配容差", stage_c.match_tolerance),
            ("match_softness", "匹配柔和度", stage_c.match_softness),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                GROUP,
                label,
                PropertyValue::Float(default),
                Some(0.0),
                Some(f64::from(crate::FILM_GRAIN_MAX_MATCH_NORMALIZED)),
                Some(0.01),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "match_invert",
            GROUP,
            "反转匹配",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "matte_source",
            GROUP,
            "蒙版图层",
            PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
            None,
            None,
            None,
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "matte_channel",
            GROUP,
            "蒙版模式",
            crate::FilmGrainMatteChannel::DEFAULT.as_key(),
            crate::FilmGrainMatteChannel::ALL
                .into_iter()
                .map(|channel| {
                    let key = channel.as_key();
                    ParameterEnumOption::new(
                        key,
                        channel.caption(),
                        format!("builtin.grain.matte_channel.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "matte_size",
            GROUP,
            "如果蒙版大小不同",
            crate::FilmGrainMatteSize::DEFAULT.as_key(),
            crate::FilmGrainMatteSize::ALL
                .into_iter()
                .map(|size| {
                    let key = size.as_key();
                    ParameterEnumOption::new(
                        key,
                        size.caption(),
                        format!("builtin.grain.matte_size.{key}"),
                    )
                })
                .collect(),
        );
        // FLM-01 Stage D: the clean-room preset menu stays under the
        // existing 颗粒 group; the six viewer-preview controls live in
        // their own 颗粒预览区域 group. The preset is a real stored menu
        // whose profile scales the kernel; the preview values are validated
        // in every Viewing Mode and only add the generic PreviewWindow
        // observation node when view = preview (default final ignores them).
        define_builtin_enum_property(
            properties,
            effect_type,
            "preset",
            GROUP,
            "预设",
            crate::FilmGrainPreset::DEFAULT.as_key(),
            crate::FilmGrainPreset::ALL
                .into_iter()
                .map(|preset| {
                    let key = preset.as_key();
                    ParameterEnumOption::new(
                        key,
                        preset.caption(),
                        format!("builtin.grain.preset.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "view",
            PREVIEW_GROUP,
            "查看模式",
            crate::FilmGrainView::DEFAULT.as_key(),
            crate::FilmGrainView::ALL
                .into_iter()
                .map(|view| {
                    let key = view.as_key();
                    ParameterEnumOption::new(
                        key,
                        view.caption(),
                        format!("builtin.grain.view.{key}"),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "preview_center",
            PREVIEW_GROUP,
            "预览中心",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::FILM_GRAIN_DEFAULT_PREVIEW_CENTER[0],
                crate::FILM_GRAIN_DEFAULT_PREVIEW_CENTER[1],
            )),
            None,
            None,
            None,
        );
        for (parameter, label, default) in [
            (
                "preview_width",
                "宽度",
                crate::FILM_GRAIN_DEFAULT_PREVIEW_WIDTH,
            ),
            (
                "preview_height",
                "高度",
                crate::FILM_GRAIN_DEFAULT_PREVIEW_HEIGHT,
            ),
        ] {
            define_builtin_property(
                properties,
                effect_type,
                parameter,
                PREVIEW_GROUP,
                label,
                PropertyValue::Float(default),
                Some(f64::from(crate::FILM_GRAIN_MIN_PREVIEW_SIZE)),
                Some(f64::from(crate::FILM_GRAIN_MAX_PREVIEW_SIZE)),
                Some(1.0),
            );
        }
        define_builtin_property(
            properties,
            effect_type,
            "preview_border",
            PREVIEW_GROUP,
            "显示方框",
            PropertyValue::Bool(crate::FILM_GRAIN_DEFAULT_PREVIEW_BORDER),
            None,
            None,
            None,
        );
        // Like tint_color/match_color, the stored value is RGBA; all four
        // channels are hard-bounded 0..=1 and validated by the builder.
        define_builtin_property(
            properties,
            effect_type,
            "preview_border_color",
            PREVIEW_GROUP,
            "方框颜色",
            PropertyValue::Color(Color {
                r: crate::FILM_GRAIN_DEFAULT_PREVIEW_BORDER_COLOR[0],
                g: crate::FILM_GRAIN_DEFAULT_PREVIEW_BORDER_COLOR[1],
                b: crate::FILM_GRAIN_DEFAULT_PREVIEW_BORDER_COLOR[2],
                a: crate::FILM_GRAIN_DEFAULT_PREVIEW_BORDER_COLOR[3],
            }),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let amount_id = builtin_parameter_id(effect_type, "amount");
        Arc::new(move |effect, context, graph| {
            match crate::film_grain::film_grain_grade_from_node(
                effect,
                context.time,
                context.frame_context,
            ) {
                Ok(Some(grade)) => {
                    // Fresh additive v2: emit the Float32 lattice grain op
                    // unless the exact validated grade is the identity.
                    // Never fall back to the legacy amount path; the old
                    // amount/size are inert here.
                    let original = graph.current_output();
                    let stage_d =
                        crate::film_grain::film_grain_stage_d_from_node(effect, context.time)
                            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: error.to_string(),
                            })?;
                    // Stage D's viewer-only comparison window is compiled
                    // before the identity early return: a preview box with a
                    // non-zero border alpha is still a real observation of
                    // original vs original even when grain is off.
                    let preview = match stage_d {
                        Some(stage) if stage.view == crate::FilmGrainView::Preview => {
                            let window = crate::EffectPreviewWindow::new(
                                stage.center,
                                [stage.width, stage.height],
                                stage.border,
                            )
                            .ok_or_else(|| {
                                EffectGraphBuildError::InvalidAuthorState {
                                    effect_key: effect.effect_type.key(),
                                    effect_id: effect.id,
                                    reason: "invalid Film Grain preview window".to_owned(),
                                }
                            })?;
                            Some((window, stage.border))
                        }
                        _ => None,
                    };
                    if grade.is_identity() {
                        if let Some((window, border)) = preview
                            && border[3] > 0.0
                        {
                            let node = graph.add_preview_window(original, original, window);
                            graph.set_current_output(node);
                        }
                        return Ok(());
                    }
                    graph.append_unary(EffectRenderOp::FilmGrain { grade });
                    let graded = graph.current_output();
                    // Stage C appends the matte/mask branch around the
                    // unchanged FilmGrain node. Stage-A/B nodes and default
                    // Stage-C nodes (blend_amount = 0) leave the graph
                    // byte-for-byte identical to the Stage-B graph.
                    let matte =
                        crate::film_grain::film_grain_stage_c_from_node(effect, context.time)
                            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: error.to_string(),
                            })?;
                    if let Some(matte) = matte
                        && matte.blend_amount > 0.0
                        && let Some(matte_node) = crate::film_grain::append_film_grain_matte(
                            effect, context, graph, original, &matte,
                        )?
                    {
                        let mixed = graph.add_matte_mix_with_amount(
                            graded,
                            original,
                            matte_node,
                            matte.mix_amount(),
                        );
                        graph.set_current_output(mixed);
                    }
                    // Stage D viewer-only preview compares the entering
                    // picture with the final processed output after any
                    // MatteMix. `view = final` never compiles a window, so
                    // its preview values stay semantically inert.
                    if let Some((window, border)) = preview
                        && (graph.current_output() != original || border[3] > 0.0)
                    {
                        let node =
                            graph.add_preview_window(original, graph.current_output(), window);
                        graph.set_current_output(node);
                    }
                    Ok(())
                }
                Ok(None) => {
                    // Frozen legacy amount/size subset: unchanged old path.
                    // Only `amount` is ever read; `size` stays inert.
                    let amount = effect.evaluate_f32_parameter(&amount_id, context.time, 0.0);
                    if amount.abs() > 1.0e-4 {
                        graph.append_unary(EffectRenderOp::Grain { amount });
                    }
                    Ok(())
                }
                Err(error) => Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                }),
            }
        })
    }),
};

pub(super) static NOISE: Builtin =
    Builtin {
        define: |properties, effect_type| {
            define_builtin_property(
                properties,
                effect_type,
                "amount",
                "噪点",
                "杂色数量",
                PropertyValue::Float(0.0),
                Some(0.0),
                Some(crate::NOISE_MAX_AMOUNT_PERCENT as f64),
                Some(0.1),
            );
            define_builtin_enum_property(
                properties,
                effect_type,
                "noise_type",
                "噪点",
                "杂色类型",
                "rgb",
                vec![
                    ParameterEnumOption::new("rgb", "RGB 噪波", "mondrian.effect.noise.type.rgb"),
                    ParameterEnumOption::new("hls", "亮度噪波", "mondrian.effect.noise.type.hls"),
                ],
            );
            define_builtin_property(
                properties,
                effect_type,
                "clip",
                "噪点",
                "剪切",
                PropertyValue::Int(1),
                Some(0.0),
                Some(1.0),
                Some(1.0),
            );
        },
        factory: Factory::Frame(|effect_type| {
            let amount_id = builtin_parameter_id(effect_type, "amount");
            let noise_type_id = builtin_parameter_id(effect_type, "noise_type");
            let clip_id = builtin_parameter_id(effect_type, "clip");
            Arc::new(move |effect, context, graph| {
                let amount = effect.evaluate_f32_parameter(&amount_id, context.time, 0.0)
                    / crate::NOISE_MAX_AMOUNT_PERCENT;
                let noise_type =
                    match effect.evaluate_parameter(&noise_type_id, context.time) {
                        Some(PropertyValue::Enum(key)) => crate::NoiseType::from_key(&key)
                            .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: format!("noise type {key} is not a declared option"),
                            })?,
                        Some(_) => {
                            return Err(EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: "noise type must be an enumeration".to_owned(),
                            })
                        }
                        None => crate::NoiseType::Rgb,
                    };
                let clip_output = match effect.evaluate_parameter(&clip_id, context.time) {
                    Some(PropertyValue::Int(value)) => value >= 1,
                    Some(_) => {
                        return Err(EffectGraphBuildError::InvalidAuthorState {
                            effect_key: effect.effect_type.key(),
                            effect_id: effect.id,
                            reason: "noise clipping must be an integer toggle".to_owned(),
                        })
                    }
                    None => true,
                };
                let grade = crate::NoiseGrade::new(amount, noise_type, clip_output);
                let Ok(grade) = grade else {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "noise amount is outside the declared range".to_owned(),
                    });
                };
                if !grade.is_identity() {
                    graph.append_unary(EffectRenderOp::Noise { grade });
                }
                Ok(())
            })
        }),
    };

pub(super) static JPEG_DAMAGE: Builtin = Builtin {
    define: |properties, effect_type| {
        // The default is deliberately not the identity: quality 10 at the
        // base grid is already a visibly damaged frame, which is what the
        // effect is for. Pulling all four numbers back to their identity
        // values elides the node in the graph builder.
        define_builtin_property(
            properties,
            effect_type,
            "quality",
            "JPEG 损坏",
            "质量",
            PropertyValue::Float(crate::JPEG_DAMAGE_DEFAULT_QUALITY),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "resolution",
            "JPEG 损坏",
            "分辨率",
            PropertyValue::Float(crate::JPEG_DAMAGE_DEFAULT_RESOLUTION),
            Some(1.0),
            Some(crate::JPEG_DAMAGE_MAX_RESOLUTION as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "macroblock_aspect",
            "JPEG 损坏",
            "宏块宽高比",
            PropertyValue::Float(crate::JPEG_DAMAGE_DEFAULT_MACROBLOCK_ASPECT),
            Some(crate::JPEG_DAMAGE_MIN_MACROBLOCK_ASPECT as f64),
            Some(crate::JPEG_DAMAGE_MAX_MACROBLOCK_ASPECT as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "frequency_scale",
            "JPEG 损坏",
            "频率缩放",
            PropertyValue::Float(crate::JPEG_DAMAGE_DEFAULT_FREQUENCY_SCALE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "scaling_component",
            "JPEG 损坏",
            "缩放组件",
            crate::JPEG_DAMAGE_DEFAULT_COMPONENT.as_key(),
            crate::JpegDamageScalingComponent::ALL
                .iter()
                .map(|component| {
                    let key = component.as_key();
                    ParameterEnumOption::new(
                        key,
                        component.label(),
                        format!("mondrian.effect.jpeg_damage.scaling_component.{key}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let quality_id = builtin_parameter_id(effect_type, "quality");
        let resolution_id = builtin_parameter_id(effect_type, "resolution");
        let aspect_id = builtin_parameter_id(effect_type, "macroblock_aspect");
        let frequency_id = builtin_parameter_id(effect_type, "frequency_scale");
        let component_id = builtin_parameter_id(effect_type, "scaling_component");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            let number = |id: &ParameterId,
                          name: &str,
                          fallback: f32|
             -> Result<f32, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("JPEG damage {name} must be a number"))),
                    None => Ok(fallback),
                }
            };
            let quality = number(&quality_id, "quality", crate::JPEG_DAMAGE_DEFAULT_QUALITY)?;
            let resolution = number(
                &resolution_id,
                "resolution",
                crate::JPEG_DAMAGE_DEFAULT_RESOLUTION,
            )?;
            let aspect = number(
                &aspect_id,
                "macroblock aspect",
                crate::JPEG_DAMAGE_DEFAULT_MACROBLOCK_ASPECT,
            )?;
            let frequency = number(
                &frequency_id,
                "frequency scale",
                crate::JPEG_DAMAGE_DEFAULT_FREQUENCY_SCALE,
            )?;
            let component = match effect.evaluate_parameter(&component_id, context.time) {
                // Fail closed: an unknown component is an authoring error,
                // never a silent fallback to the default.
                Some(PropertyValue::Enum(key)) => crate::JpegDamageScalingComponent::from_key(&key)
                    .ok_or_else(|| {
                        invalid(format!(
                            "JPEG damage scaling component {key} is not a declared option"
                        ))
                    })?,
                Some(_) => {
                    return Err(invalid(
                        "JPEG damage scaling component must be an enumeration".to_owned(),
                    ));
                }
                None => crate::JPEG_DAMAGE_DEFAULT_COMPONENT,
            };
            let grade =
                crate::JpegDamageGrade::new(quality, resolution, aspect, frequency, component)
                    .map_err(|error| invalid(error.to_string()))?;
            // The default parameters are not the identity — quality ten is
            // visible damage — but pulling every number back to its neutral
            // value elides the node instead of leaving a no-op behind.
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::JpegDamage { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SCANLINES: Builtin = Builtin {
    define: |properties, effect_type| {
        // The nineteen authored values mirror Resolve's ScanlineV2: the band
        // geometry, the two band colours, the per-channel phase offsets and
        // the composite controls. The frame size enters the phase at render
        // time, so no value here depends on a pixel position.
        define_builtin_property(
            properties,
            effect_type,
            "appearance",
            "扫描线",
            "外观",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_APPEARANCE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "frequency",
            "扫描线",
            "扫描线频率",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_FREQUENCY),
            Some(crate::SCANLINES_MIN_FREQUENCY as f64),
            Some(crate::SCANLINES_MAX_FREQUENCY as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "sharpness",
            "扫描线",
            "扫描线锐度",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_SHARPNESS),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "angle",
            "扫描线",
            "扫描线角度",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_ANGLE_DEGREES),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "line_width",
            "扫描线",
            "线条宽度",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_LINE_WIDTH),
            Some(crate::SCANLINES_MIN_LINE_WIDTH as f64),
            Some(crate::SCANLINES_MAX_LINE_WIDTH as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "shift",
            "扫描线",
            "扫描线移位",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_SHIFT),
            Some(-1.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "colour",
            "扫描线",
            "色彩",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COLOUR),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color1_red",
            "扫描线",
            "色彩1 红",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COLOR1[0]),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color1_green",
            "扫描线",
            "色彩1 绿",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COLOR1[1]),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color1_blue",
            "扫描线",
            "色彩1 蓝",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COLOR1[2]),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color2_red",
            "扫描线",
            "色彩2 红",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COLOR2[0]),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color2_green",
            "扫描线",
            "色彩2 绿",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COLOR2[1]),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "color2_blue",
            "扫描线",
            "色彩2 蓝",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COLOR2[2]),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "red_offset",
            "扫描线",
            "红色偏移",
            PropertyValue::Float(0.0),
            Some(-1.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "green_offset",
            "扫描线",
            "绿色偏移",
            PropertyValue::Float(0.0),
            Some(-1.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blue_offset",
            "扫描线",
            "蓝色偏移",
            PropertyValue::Float(0.0),
            Some(-1.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "composite",
            "扫描线",
            "合成",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_COMPOSITE),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "lines_only",
            "扫描线",
            "仅显示扫描线",
            PropertyValue::Float(crate::SCANLINES_DEFAULT_LINES_ONLY),
            Some(0.0),
            Some(1.0),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "composite_type",
            "扫描线",
            "合成类型",
            crate::ScanlinesComposite::Overlay.as_key(),
            crate::ScanlinesComposite::ALL
                .iter()
                .map(|composite| {
                    let key = composite.as_key();
                    ParameterEnumOption::new(
                        key,
                        composite.label(),
                        format!("mondrian.effect.scanlines.composite_type.{key}"),
                    )
                })
                .collect(),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let composite_type_id = builtin_parameter_id(effect_type, "composite_type");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            fn read(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                parameter: &str,
                fallback: f32,
            ) -> Result<f32, EffectGraphBuildError> {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("扫描线的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            let defaults = crate::ScanlinesParameters::default();
            let mut parameters = defaults;
            parameters.appearance =
                read(effect, context, &invalid, "appearance", defaults.appearance)?;
            parameters.frequency =
                read(effect, context, &invalid, "frequency", defaults.frequency)?;
            parameters.sharpness =
                read(effect, context, &invalid, "sharpness", defaults.sharpness)?;
            parameters.angle_degrees =
                read(effect, context, &invalid, "angle", defaults.angle_degrees)?;
            parameters.line_width =
                read(effect, context, &invalid, "line_width", defaults.line_width)?;
            parameters.shift = read(effect, context, &invalid, "shift", defaults.shift)?;
            parameters.colour = read(effect, context, &invalid, "colour", defaults.colour)?;
            parameters.color1 = [
                read(effect, context, &invalid, "color1_red", defaults.color1[0])?,
                read(
                    effect,
                    context,
                    &invalid,
                    "color1_green",
                    defaults.color1[1],
                )?,
                read(effect, context, &invalid, "color1_blue", defaults.color1[2])?,
            ];
            parameters.color2 = [
                read(effect, context, &invalid, "color2_red", defaults.color2[0])?,
                read(
                    effect,
                    context,
                    &invalid,
                    "color2_green",
                    defaults.color2[1],
                )?,
                read(effect, context, &invalid, "color2_blue", defaults.color2[2])?,
            ];
            parameters.red_offset =
                read(effect, context, &invalid, "red_offset", defaults.red_offset)?;
            parameters.green_offset = read(
                effect,
                context,
                &invalid,
                "green_offset",
                defaults.green_offset,
            )?;
            parameters.blue_offset = read(
                effect,
                context,
                &invalid,
                "blue_offset",
                defaults.blue_offset,
            )?;
            parameters.composite =
                read(effect, context, &invalid, "composite", defaults.composite)?;
            parameters.lines_only =
                read(effect, context, &invalid, "lines_only", defaults.lines_only)?;
            parameters.composite_type =
                match effect.evaluate_enum_parameter(&composite_type_id, context.time) {
                    Some(key) => crate::ScanlinesComposite::from_key(&key)
                        .ok_or_else(|| invalid("扫描线的合成类型未知".to_string()))?,
                    None => defaults.composite_type,
                };
            let grade = crate::ScanlinesGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Scanlines { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static LIGHT_LEAK: Builtin = Builtin {
    define: |properties, effect_type| {
        // The seven authored values mirror the specified leak: the
        // intensity and tint of the added light, its streak geometry, the
        // striation spacing, the composite mode and the per-frame flicker.
        define_builtin_property(
            properties,
            effect_type,
            "intensity",
            "漏光",
            "强度",
            PropertyValue::Float(crate::LIGHT_LEAK_DEFAULT_INTENSITY),
            Some(crate::LIGHT_LEAK_MIN_INTENSITY as f64),
            Some(crate::LIGHT_LEAK_MAX_INTENSITY as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "colour",
            "漏光",
            "颜色",
            PropertyValue::Color(Color {
                r: crate::LIGHT_LEAK_DEFAULT_COLOUR[0],
                g: crate::LIGHT_LEAK_DEFAULT_COLOUR[1],
                b: crate::LIGHT_LEAK_DEFAULT_COLOUR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "angle",
            "漏光",
            "角度",
            PropertyValue::Float(crate::LIGHT_LEAK_DEFAULT_ANGLE_DEGREES),
            Some(-180.0),
            Some(180.0),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "position",
            "漏光",
            "位置",
            PropertyValue::Vec2(glam::Vec2::new(
                crate::LIGHT_LEAK_DEFAULT_POSITION[0],
                crate::LIGHT_LEAK_DEFAULT_POSITION[1],
            )),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "speed",
            "漏光",
            "速度",
            PropertyValue::Float(crate::LIGHT_LEAK_DEFAULT_SPEED),
            Some(crate::LIGHT_LEAK_MIN_SPEED as f64),
            Some(crate::LIGHT_LEAK_MAX_SPEED as f64),
            Some(0.1),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "blend",
            "漏光",
            "混合模式",
            crate::LightLeakBlend::Screen.as_key(),
            crate::LightLeakBlend::ALL
                .iter()
                .map(|blend| {
                    ParameterEnumOption::new(
                        blend.as_key(),
                        blend.label(),
                        format!("mondrian.effect.light_leak.blend.{}", blend.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "flicker",
            "漏光",
            "闪烁",
            PropertyValue::Float(crate::LIGHT_LEAK_DEFAULT_FLICKER),
            Some(crate::LIGHT_LEAK_MIN_FLICKER as f64),
            Some(crate::LIGHT_LEAK_MAX_FLICKER as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let colour_id = builtin_parameter_id(effect_type, "colour");
        let position_id = builtin_parameter_id(effect_type, "position");
        let blend_id = builtin_parameter_id(effect_type, "blend");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            fn read(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                parameter: &str,
                fallback: f32,
            ) -> Result<f32, EffectGraphBuildError> {
                let id = builtin_parameter_id(&effect.effect_type, parameter);
                match effect.evaluate_parameter(&id, context.time) {
                    Some(PropertyValue::Float(value)) => Ok(value),
                    Some(PropertyValue::Int(value)) => Ok(value as f32),
                    Some(_) => Err(invalid(format!("漏光的参数 {parameter} 必须是数值"))),
                    None => Ok(fallback),
                }
            }
            let defaults = crate::LightLeakParameters::default();
            let mut parameters = defaults;
            parameters.intensity =
                read(effect, context, &invalid, "intensity", defaults.intensity)?;
            match effect.evaluate_parameter(&colour_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.colour = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("漏光的颜色必须是颜色值".to_string())),
                None => {}
            }
            parameters.angle_degrees =
                read(effect, context, &invalid, "angle", defaults.angle_degrees)?;
            match effect.evaluate_parameter(&position_id, context.time) {
                Some(PropertyValue::Vec2(position)) => {
                    parameters.position = [position.x, position.y];
                }
                Some(_) => return Err(invalid("漏光的位置必须是二维坐标".to_string())),
                None => {}
            }
            parameters.speed = read(effect, context, &invalid, "speed", defaults.speed)?;
            if let Some(key) = effect.evaluate_enum_parameter(&blend_id, context.time) {
                parameters.blend = crate::LightLeakBlend::from_key(&key)
                    .ok_or_else(|| invalid("漏光的混合模式未知".to_string()))?;
            }
            parameters.flicker = read(effect, context, &invalid, "flicker", defaults.flicker)?;
            let grade = crate::LightLeakGrade::new(parameters)
                .map_err(|error| invalid(error.to_string()))?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::LightLeak { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static FILM_DAMAGE: Builtin = Builtin {
    define: film_damage::define_properties,
    factory: Factory::Frame(film_damage::graph_builder),
};
