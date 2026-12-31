use crate::EffectNode;
use mondrian_core::{OcioEffectOperation, OcioSceneCdl, PropertyValue, TimelineTime};

pub(crate) const CDL_ROWS: [(&str, &str); 10] = [
    ("slope_red", "红色斜率"),
    ("slope_green", "绿色斜率"),
    ("slope_blue", "蓝色斜率"),
    ("offset_red", "红色偏移"),
    ("offset_green", "绿色偏移"),
    ("offset_blue", "蓝色偏移"),
    ("power_red", "红色幂次"),
    ("power_green", "绿色幂次"),
    ("power_blue", "蓝色幂次"),
    ("saturation", "饱和度"),
];

/// Mutually exclusive operations of the OCIO effect. Each uses only the
/// parameters visible in its inspector, all frozen at preparation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcioTransformMode {
    /// Named color space conversion, normalized back to scene-linear.
    Convert,
    /// Decode already rendered input into the project's working space.
    DisplayInput,
    /// Apply a project Look in its specified process space.
    Look,
    /// Apply a pinned, self-contained LUT to working-space values.
    File,
    /// Apply scene-linear, unclamped ASC controls.
    Cdl,
}

impl OcioTransformMode {
    pub(crate) const ALL: [Self; 5] = [
        Self::Convert,
        Self::DisplayInput,
        Self::Look,
        Self::File,
        Self::Cdl,
    ];

    /// Stable authoring key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Convert => "convert",
            Self::DisplayInput => "display_input",
            Self::Look => "look",
            Self::File => "file",
            Self::Cdl => "cdl",
        }
    }

    pub(crate) const fn caption(self) -> &'static str {
        match self {
            Self::Convert => "色彩空间转换",
            Self::DisplayInput => "显示输入解码（逆视图）",
            Self::Look => "项目外观",
            Self::File => "已固定的查找表",
            Self::Cdl => "场景线性 CDL",
        }
    }

    /// Read the non-animated authoring selector.
    pub fn from_node(effect: &EffectNode) -> Option<Self> {
        let key = effect.evaluate_enum_parameter(
            &effect.effect_type.parameter_id("mode").ok()?,
            TimelineTime::ZERO,
        )?;
        Self::ALL.into_iter().find(|mode| mode.key() == key)
    }

    /// Whether a local parameter name participates in this operation.
    pub fn uses(self, name: &str) -> bool {
        name == "mode"
            || match self {
                Self::Convert => matches!(name, "input_color_space" | "output_color_space"),
                Self::DisplayInput => matches!(name, "display" | "view"),
                Self::Look => name == "look",
                Self::File => name == "file",
                Self::Cdl => CDL_ROWS.iter().any(|&(key, _)| name == key),
            }
    }

    pub(super) fn operation(
        self,
        effect: &EffectNode,
    ) -> Result<OcioEffectOperation, (&'static str, String)> {
        let id = |key: &str| effect.effect_type.parameter_id(key).expect("OCIO parameter");
        let text = |key: &'static str| {
            effect
                .evaluate_text_parameter(&id(key), TimelineTime::ZERO)
                .ok_or_else(|| (key, format!("OCIO {key} requires a project selection")))
        };
        Ok(match self {
            Self::Convert => OcioEffectOperation::Convert,
            Self::DisplayInput => {
                OcioEffectOperation::DisplayInput { display: text("display")?, view: text("view")? }
            }
            Self::Look => OcioEffectOperation::Look(text("look")?),
            Self::File => OcioEffectOperation::PinnedLut(text("file")?),
            Self::Cdl => {
                let mut values = OcioSceneCdl::IDENTITY;
                for ((param, _), value) in CDL_ROWS.into_iter().zip(values.iter_mut()) {
                    let Some(PropertyValue::Float(n)) =
                        effect.evaluate_parameter(&id(param), TimelineTime::ZERO)
                    else {
                        return Err((param, format!("OCIO {param} requires a float")));
                    };
                    *value = n;
                }
                OcioEffectOperation::Cdl(OcioSceneCdl::new(values).map_err(|e| ("mode", e))?)
            }
        })
    }
}
