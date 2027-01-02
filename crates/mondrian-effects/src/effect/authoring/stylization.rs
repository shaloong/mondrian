//! Property schemas and graph factories for stylization.

use super::*;

pub(super) static FIND_EDGES: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "查找边缘",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "invert",
            "查找边缘",
            "反转",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        let invert_id = builtin_parameter_id(effect_type, "invert");
        Arc::new(move |effect, context, graph| {
            let blend = effect.evaluate_f32_parameter(&blend_id, context.time, 0.0);
            let invert = match effect.evaluate_parameter(&invert_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "find edges invert must be a boolean".to_owned(),
                    });
                }
                None => false,
            };
            let grade = crate::FindEdgesGrade::new(blend, invert).map_err(|error| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                }
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::FindEdges { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static EMBOSS: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "direction",
            "浮雕",
            "光照方向",
            PropertyValue::Float(45.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "relief",
            "浮雕",
            "起伏",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(crate::EMBOSS_MAX_RELIEF as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "contrast",
            "浮雕",
            "对比度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(crate::EMBOSS_MAX_CONTRAST_PERCENT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "浮雕",
            "与原始图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let direction_id = builtin_parameter_id(effect_type, "direction");
        let relief_id = builtin_parameter_id(effect_type, "relief");
        let contrast_id = builtin_parameter_id(effect_type, "contrast");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let grade = crate::EmbossGrade::for_space(
                effect.evaluate_f32_parameter(&direction_id, context.time, 45.0),
                effect.evaluate_f32_parameter(&relief_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&contrast_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&blend_id, context.time, 0.0),
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Emboss { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static COLOR_EMBOSS: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "direction",
            "色彩浮雕",
            "光照方向",
            PropertyValue::Float(45.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "relief",
            "色彩浮雕",
            "起伏",
            PropertyValue::Float(1.0),
            Some(0.0),
            Some(crate::COLOR_EMBOSS_MAX_RELIEF as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "contrast",
            "色彩浮雕",
            "对比度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(crate::COLOR_EMBOSS_MAX_CONTRAST_PERCENT as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "色彩浮雕",
            "与原图像混合",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(100.0),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let direction_id = builtin_parameter_id(effect_type, "direction");
        let relief_id = builtin_parameter_id(effect_type, "relief");
        let contrast_id = builtin_parameter_id(effect_type, "contrast");
        let blend_id = builtin_parameter_id(effect_type, "blend_with_original");
        Arc::new(move |effect, context, graph| {
            let grade = crate::ColorEmbossGrade::new(
                effect.evaluate_f32_parameter(&direction_id, context.time, 45.0),
                effect.evaluate_f32_parameter(&relief_id, context.time, 1.0),
                effect.evaluate_f32_parameter(&contrast_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&blend_id, context.time, 0.0) / 100.0,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::ColorEmboss { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static THRESHOLD: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "level",
            "阈值",
            "阈值",
            PropertyValue::Float(0.5),
            Some(crate::THRESHOLD_MIN_LEVEL as f64),
            Some(crate::THRESHOLD_MAX_LEVEL as f64),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let level_id = builtin_parameter_id(effect_type, "level");
        Arc::new(move |effect, context, graph| {
            let grade = crate::ThresholdGrade::for_space(
                effect.evaluate_f32_parameter(&level_id, context.time, 0.5),
                context.working_color_space,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            graph.append_unary(EffectRenderOp::Threshold { grade });
            Ok(())
        })
    }),
};

pub(super) static MOSAIC: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "horizontal",
            "马赛克",
            "水平块",
            PropertyValue::Int(10),
            Some(crate::MOSAIC_MIN_BLOCK_PIXELS as f64),
            Some(crate::MOSAIC_MAX_BLOCK_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "vertical",
            "马赛克",
            "垂直块",
            PropertyValue::Int(10),
            Some(crate::MOSAIC_MIN_BLOCK_PIXELS as f64),
            Some(crate::MOSAIC_MAX_BLOCK_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "sharp_colors",
            "马赛克",
            "使用颜色",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let horizontal_id = builtin_parameter_id(effect_type, "horizontal");
        let vertical_id = builtin_parameter_id(effect_type, "vertical");
        let sharp_id = builtin_parameter_id(effect_type, "sharp_colors");
        Arc::new(move |effect, context, graph| {
            let horizontal = match effect.evaluate_parameter(&horizontal_id, context.time) {
                Some(PropertyValue::Int(value)) => value,
                _ => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "mosaic horizontal block must be an integer".to_owned(),
                    });
                }
            };
            let vertical = match effect.evaluate_parameter(&vertical_id, context.time) {
                Some(PropertyValue::Int(value)) => value,
                _ => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "mosaic vertical block must be an integer".to_owned(),
                    });
                }
            };
            let sharp_colors = match effect.evaluate_parameter(&sharp_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                _ => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "mosaic sharp colours flag must be a boolean".to_owned(),
                    });
                }
            };
            let grade = crate::MosaicGrade::new(
                u32::try_from(horizontal).map_err(|_| {
                    EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "mosaic horizontal block must be positive".to_owned(),
                    }
                })?,
                u32::try_from(vertical).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "mosaic vertical block must be positive".to_owned(),
                })?,
                sharp_colors,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Mosaic { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static POSTERIZE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "levels",
            "色调分离",
            "级别",
            PropertyValue::Int(7),
            Some(crate::POSTERIZE_MIN_LEVELS as f64),
            Some(crate::POSTERIZE_MAX_LEVELS as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let levels_id = builtin_parameter_id(effect_type, "levels");
        Arc::new(move |effect, context, graph| {
            let levels = match effect.evaluate_parameter(&levels_id, context.time) {
                Some(PropertyValue::Int(value)) => value,
                _ => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "posterize levels must be an integer".to_owned(),
                    });
                }
            };
            let levels =
                u32::try_from(levels).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: "posterize levels must be positive".to_owned(),
                })?;
            let grade = crate::PosterizeGrade::new(levels).map_err(|error| {
                EffectGraphBuildError::InvalidAuthorState {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    reason: error.to_string(),
                }
            })?;
            graph.append_unary(EffectRenderOp::Posterize { grade });
            Ok(())
        })
    }),
};

const DEFAULT_TILE_CENTER: f32 = 128.0;

pub(super) static MOTION_TILE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "center_x",
            "拼贴",
            "拼贴中心 X",
            PropertyValue::Float(DEFAULT_TILE_CENTER),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "center_y",
            "拼贴",
            "拼贴中心 Y",
            PropertyValue::Float(DEFAULT_TILE_CENTER),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "tile_width",
            "拼贴",
            "拼贴宽度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(crate::MOTION_TILE_MAX_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "tile_height",
            "拼贴",
            "拼贴高度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(crate::MOTION_TILE_MAX_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "output_width",
            "输出",
            "输出宽度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(crate::MOTION_TILE_MAX_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "output_height",
            "输出",
            "输出高度",
            PropertyValue::Float(100.0),
            Some(0.0),
            Some(crate::MOTION_TILE_MAX_PERCENT as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mirror_edges",
            "拼贴",
            "镜像边缘",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "phase",
            "拼贴",
            "相位",
            PropertyValue::Float(0.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "horizontal_phase",
            "拼贴",
            "水平位移",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let center_x_id = builtin_parameter_id(effect_type, "center_x");
        let center_y_id = builtin_parameter_id(effect_type, "center_y");
        let tile_width_id = builtin_parameter_id(effect_type, "tile_width");
        let tile_height_id = builtin_parameter_id(effect_type, "tile_height");
        let output_width_id = builtin_parameter_id(effect_type, "output_width");
        let output_height_id = builtin_parameter_id(effect_type, "output_height");
        let mirror_id = builtin_parameter_id(effect_type, "mirror_edges");
        let phase_id = builtin_parameter_id(effect_type, "phase");
        let horizontal_phase_id = builtin_parameter_id(effect_type, "horizontal_phase");
        Arc::new(move |effect, context, graph| {
            let mirror_edges = match effect.evaluate_parameter(&mirror_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "motion tile mirror edges must be a boolean".to_owned(),
                    })
                }
                None => false,
            };
            let grade = crate::MotionTileGrade::new(
                [
                    effect.evaluate_f32_parameter(&center_x_id, context.time, DEFAULT_TILE_CENTER),
                    effect.evaluate_f32_parameter(&center_y_id, context.time, DEFAULT_TILE_CENTER),
                ],
                effect.evaluate_f32_parameter(&tile_width_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&tile_height_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&output_width_id, context.time, 100.0),
                effect.evaluate_f32_parameter(&output_height_id, context.time, 100.0),
                mirror_edges,
                effect.evaluate_f32_parameter(&phase_id, context.time, 0.0),
                effect.evaluate_f32_parameter(&horizontal_phase_id, context.time, 0.0),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            // Before the raster extent is known only the unmodified preset
            // is a no-op. A centre edit alone translates the repeated field.
            if !grade.is_identity() || grade.center() != [DEFAULT_TILE_CENTER; 2] {
                graph.append_unary(EffectRenderOp::MotionTile { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static KALEIDOSCOPE: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "center_x",
            "万花筒",
            "Center X",
            PropertyValue::Float(128.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "center_y",
            "万花筒",
            "Center Y",
            PropertyValue::Float(128.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "size",
            "万花筒",
            "尺寸",
            PropertyValue::Float(20.0),
            Some(crate::KALEIDOSCOPE_MIN_SIZE as f64),
            Some(crate::KALEIDOSCOPE_MAX_SIZE as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "mirroring",
            "万花筒",
            "镜像",
            PropertyValue::Int(6),
            Some(crate::KALEIDOSCOPE_MIN_MIRRORING as f64),
            Some(crate::KALEIDOSCOPE_MAX_MIRRORING as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "rotation",
            "万花筒",
            "旋转",
            PropertyValue::Float(0.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "floating_center",
            "万花筒",
            "浮动中心",
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    },
    factory: Factory::Frame(|effect_type| {
        let center_x_id = builtin_parameter_id(effect_type, "center_x");
        let center_y_id = builtin_parameter_id(effect_type, "center_y");
        let size_id = builtin_parameter_id(effect_type, "size");
        let mirroring_id = builtin_parameter_id(effect_type, "mirroring");
        let rotation_id = builtin_parameter_id(effect_type, "rotation");
        let floating_id = builtin_parameter_id(effect_type, "floating_center");
        Arc::new(move |effect, context, graph| {
            let mirroring = match effect.evaluate_parameter(&mirroring_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    u32::try_from(value).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "kaleidoscope mirroring must be a positive integer".to_owned(),
                    })?
                }
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "kaleidoscope mirroring must be an integer".to_owned(),
                    })
                }
                None => 6,
            };
            let floating_center = match effect.evaluate_parameter(&floating_id, context.time) {
                Some(PropertyValue::Bool(value)) => value,
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "kaleidoscope floating centre must be a boolean".to_owned(),
                    })
                }
                None => false,
            };
            let grade = crate::KaleidoscopeGrade::new(
                [
                    effect.evaluate_f32_parameter(&center_x_id, context.time, 128.0),
                    effect.evaluate_f32_parameter(&center_y_id, context.time, 128.0),
                ],
                effect.evaluate_f32_parameter(&size_id, context.time, 20.0),
                mirroring,
                effect.evaluate_f32_parameter(&rotation_id, context.time, 0.0),
                floating_center,
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Kaleidoscope { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static BEVEL: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "thickness",
            "斜面与浮雕",
            "边缘厚度",
            PropertyValue::Float(2.0),
            Some(0.0),
            Some(crate::BEVEL_MAX_THICKNESS as f64),
            Some(0.1),
        );
        define_builtin_property(
            properties,
            effect_type,
            "angle",
            "斜面与浮雕",
            "灯光角度",
            PropertyValue::Float(-60.0),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "light_color",
            "斜面与浮雕",
            "灯光颜色",
            PropertyValue::Color(Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "intensity",
            "斜面与浮雕",
            "灯光强度",
            PropertyValue::Float(0.4),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let thickness_id = builtin_parameter_id(effect_type, "thickness");
        let angle_id = builtin_parameter_id(effect_type, "angle");
        let light_color_id = builtin_parameter_id(effect_type, "light_color");
        let intensity_id = builtin_parameter_id(effect_type, "intensity");
        Arc::new(move |effect, context, graph| {
            let light_color = match effect.evaluate_parameter(&light_color_id, context.time) {
                Some(PropertyValue::Color(color)) => [color.r, color.g, color.b],
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "bevel light colour must be a colour".to_owned(),
                    })
                }
                None => [1.0, 1.0, 1.0],
            };
            let grade = crate::BevelGrade::new(
                effect.evaluate_f32_parameter(&thickness_id, context.time, 2.0),
                effect.evaluate_f32_parameter(&angle_id, context.time, -60.0),
                light_color,
                effect.evaluate_f32_parameter(&intensity_id, context.time, 0.4),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Bevel { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static SCATTER: Builtin = Builtin {
    define: |properties, effect_type| {
        define_builtin_property(
            properties,
            effect_type,
            "amount",
            "散射",
            "散射数量",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(crate::SCATTER_MAX_AMOUNT_PIXELS as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "copies",
            "散射",
            "副本",
            PropertyValue::Int(1),
            Some(1.0),
            Some(crate::SCATTER_MAX_COPIES as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "randomness",
            "散射",
            "散射随机性",
            PropertyValue::Float(0.0),
            Some(0.0),
            Some(1.0),
            Some(0.01),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let amount_id = builtin_parameter_id(effect_type, "amount");
        let copies_id = builtin_parameter_id(effect_type, "copies");
        let randomness_id = builtin_parameter_id(effect_type, "randomness");
        Arc::new(move |effect, context, graph| {
            let copies = match effect.evaluate_parameter(&copies_id, context.time) {
                Some(PropertyValue::Int(value)) => {
                    u32::try_from(value).map_err(|_| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "scatter copies must be a positive integer".to_owned(),
                    })?
                }
                Some(_) => {
                    return Err(EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: "scatter copies must be an integer".to_owned(),
                    })
                }
                None => 1,
            };
            let grade = crate::ScatterGrade::new(
                effect.evaluate_f32_parameter(&amount_id, context.time, 0.0),
                copies,
                effect.evaluate_f32_parameter(&randomness_id, context.time, 0.0),
            )
            .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason: error.to_string(),
            })?;
            if !grade.is_identity() {
                graph.append_unary(EffectRenderOp::Scatter { grade });
            }
            Ok(())
        })
    }),
};

pub(super) static STROBE: Builtin = Builtin {
    define: |properties, effect_type| {
        // The eight authored values mirror the kernel: the flash colour,
        // the mix weight, the schedule, the random gate, the mode, the
        // operator and the seed.
        define_builtin_property(
            properties,
            effect_type,
            "color",
            "频闪",
            "闪光颜色",
            PropertyValue::Color(Color {
                r: crate::STROBE_DEFAULT_COLOR[0],
                g: crate::STROBE_DEFAULT_COLOR[1],
                b: crate::STROBE_DEFAULT_COLOR[2],
                a: 1.0,
            }),
            None,
            None,
            None,
        );
        define_builtin_property(
            properties,
            effect_type,
            "blend_with_original",
            "频闪",
            "与原始图像混合",
            PropertyValue::Float(crate::STROBE_DEFAULT_BLEND_WITH_ORIGINAL),
            Some(crate::STROBE_MIN_BLEND_WITH_ORIGINAL as f64),
            Some(crate::STROBE_MAX_BLEND_WITH_ORIGINAL as f64),
            Some(1.0),
        );
        define_builtin_property(
            properties,
            effect_type,
            "duration",
            "频闪",
            "闪光持续时间",
            PropertyValue::Float(crate::STROBE_DEFAULT_DURATION),
            Some(crate::STROBE_MIN_DURATION as f64),
            Some(crate::STROBE_MAX_DURATION as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "interval",
            "频闪",
            "闪光间隔时间",
            PropertyValue::Float(crate::STROBE_DEFAULT_INTERVAL),
            Some(crate::STROBE_MIN_INTERVAL as f64),
            Some(crate::STROBE_MAX_INTERVAL as f64),
            Some(0.01),
        );
        define_builtin_property(
            properties,
            effect_type,
            "random_probability",
            "频闪",
            "随机闪光概率",
            PropertyValue::Float(crate::STROBE_DEFAULT_RANDOM_PROBABILITY),
            Some(crate::STROBE_MIN_RANDOM_PROBABILITY as f64),
            Some(crate::STROBE_MAX_RANDOM_PROBABILITY as f64),
            Some(1.0),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "strobe",
            "频闪",
            "闪光",
            crate::StrobeMode::ColorOnly.as_key(),
            crate::StrobeMode::ALL
                .iter()
                .map(|mode| {
                    ParameterEnumOption::new(
                        mode.as_key(),
                        mode.label(),
                        format!("builtin.strobe.strobe.{}", mode.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_enum_property(
            properties,
            effect_type,
            "operator",
            "频闪",
            "闪光运算符",
            crate::StrobeOperator::Copy.as_key(),
            crate::StrobeOperator::ALL
                .iter()
                .map(|operator| {
                    ParameterEnumOption::new(
                        operator.as_key(),
                        operator.label(),
                        format!("builtin.strobe.operator.{}", operator.as_key()),
                    )
                })
                .collect(),
        );
        define_builtin_property(
            properties,
            effect_type,
            "random_seed",
            "频闪",
            "随机植入",
            PropertyValue::Float(crate::STROBE_DEFAULT_RANDOM_SEED),
            Some(crate::STROBE_MIN_RANDOM_SEED as f64),
            Some(crate::STROBE_MAX_RANDOM_SEED as f64),
            Some(1.0),
        );
    },
    factory: Factory::Frame(|effect_type| {
        let color_id = builtin_parameter_id(effect_type, "color");
        let blend_with_original_id = builtin_parameter_id(effect_type, "blend_with_original");
        let duration_id = builtin_parameter_id(effect_type, "duration");
        let interval_id = builtin_parameter_id(effect_type, "interval");
        let random_probability_id = builtin_parameter_id(effect_type, "random_probability");
        let strobe_id = builtin_parameter_id(effect_type, "strobe");
        let operator_id = builtin_parameter_id(effect_type, "operator");
        let random_seed_id = builtin_parameter_id(effect_type, "random_seed");
        Arc::new(move |effect, context, graph| {
            let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
                effect_key: effect.effect_type.key(),
                effect_id: effect.id,
                reason,
            };
            fn read_enum<T: Copy>(
                effect: &EffectNode,
                context: EffectEvalContext,
                invalid: &dyn Fn(String) -> EffectGraphBuildError,
                id: &ParameterId,
                name: &str,
                from_key: fn(&str) -> Option<T>,
            ) -> Result<Option<T>, EffectGraphBuildError> {
                match effect.evaluate_parameter(id, context.time) {
                    Some(PropertyValue::Enum(key)) => match from_key(&key) {
                        Some(value) => Ok(Some(value)),
                        None => Err(invalid(format!("频闪的{name}没有对应的菜单项 {key}"))),
                    },
                    Some(_) => Err(invalid(format!("频闪的{name}必须是菜单项"))),
                    None => Ok(None),
                }
            }
            let defaults = crate::StrobeParameters::default();
            let mut parameters = defaults;
            match effect.evaluate_parameter(&color_id, context.time) {
                Some(PropertyValue::Color(color)) => {
                    parameters.color = [color.r, color.g, color.b];
                }
                Some(_) => return Err(invalid("频闪的闪光颜色必须是颜色值".to_string())),
                None => {}
            }
            parameters.blend_with_original = effect.evaluate_f32_parameter(
                &blend_with_original_id,
                context.time,
                defaults.blend_with_original,
            );
            parameters.duration =
                effect.evaluate_f32_parameter(&duration_id, context.time, defaults.duration);
            parameters.interval =
                effect.evaluate_f32_parameter(&interval_id, context.time, defaults.interval);
            parameters.random_probability = effect.evaluate_f32_parameter(
                &random_probability_id,
                context.time,
                defaults.random_probability,
            );
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &strobe_id,
                "闪光",
                crate::StrobeMode::from_key,
            )? {
                parameters.strobe_mode = value;
            }
            if let Some(value) = read_enum(
                effect,
                context,
                &invalid,
                &operator_id,
                "闪光运算符",
                crate::StrobeOperator::from_key,
            )? {
                parameters.operator = value;
            }
            parameters.random_seed =
                effect.evaluate_f32_parameter(&random_seed_id, context.time, defaults.random_seed);
            let grade =
                crate::StrobeGrade::new(parameters).map_err(|error| invalid(error.to_string()))?;
            // The schedule decides whether this frame flashes at all; between
            // flashes the effect contributes nothing to the graph.
            if let Some(grade) = grade.at_time(context.time.to_f64()) {
                graph.append_unary(EffectRenderOp::Strobe { grade });
            }
            Ok(())
        })
    }),
};
