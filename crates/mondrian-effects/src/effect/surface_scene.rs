//! Shared physical camera and material properties for projected sheets.
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError,
};
use crate::card_field::{CardCamera, CardLight, CardLighting, CardOrder, CardProjection};
use crate::{EffectNode, EffectType};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    Color, ParameterId, TimelineTime, VisualSourceReference,
};
use std::collections::BTreeMap;
pub(super) type MenuOptions = &'static [(&'static str, &'static str)];
const CAMERAS: MenuOptions = &[
    ("perspective", "透视"),
    ("orthographic", "正交"),
    ("corner_pin", "边角定位"),
];
const CAMERA_ORDERS: MenuOptions = &[
    ("xyzt", "XYZ → 平移"),
    ("xzyt", "XZY → 平移"),
    ("yxzt", "YXZ → 平移"),
    ("yzxt", "YZX → 平移"),
    ("zxyt", "ZXY → 平移"),
    ("zyxt", "ZYX → 平移"),
    ("txyz", "平移 → XYZ"),
    ("txzy", "平移 → XZY"),
    ("tyxz", "平移 → YXZ"),
    ("tyzx", "平移 → YZX"),
    ("tzxy", "平移 → ZXY"),
    ("tzyx", "平移 → ZYX"),
];
const LIGHTS: MenuOptions = &[
    ("parallel", "平行光"),
    ("point", "点光"),
    ("unlit", "无光照"),
];
#[derive(Clone, Copy)]
pub(super) enum Control {
    Number(f32, f64, f64),
    Count(i64, f64),
    Angle(f32),
    Point([f32; 2]),
    Toggle,
    Tint,
    Source,
    Menu(MenuOptions),
}
use Control::*;
pub(super) type Field = (&'static str, &'static str, Control);
const SCENE: [Field; 23] = [
    ("camera_system", "相机系统", Menu(CAMERAS)),
    ("camera_x", "相机 X 轴旋转", Angle(0.)),
    ("camera_y", "相机 Y 轴旋转", Angle(0.)),
    ("camera_z", "相机 Z 轴旋转", Angle(0.)),
    ("camera_position", "相机位置", Point([128., 128.])),
    (
        "camera_z_position",
        "相机 Z 位置",
        Number(2., -1000., 1000.),
    ),
    ("camera_focal", "相机焦距", Number(70., 10., 1000.)),
    ("camera_order", "相机变换顺序", Menu(CAMERA_ORDERS)),
    ("upper_left", "左上角", Point([0., 0.])),
    ("upper_right", "右上角", Point([256., 0.])),
    ("lower_left", "左下角", Point([0., 256.])),
    ("lower_right", "右下角", Point([256., 256.])),
    ("auto_focal", "自动焦距", Toggle),
    ("corner_focal", "边角定位焦距", Number(70., 10., 1000.)),
    ("light_type", "灯光类型", Menu(LIGHTS)),
    ("light_intensity", "灯光强度", Number(1., 0., 50.)),
    ("light_color", "灯光颜色", Tint),
    ("light_position", "灯光位置", Point([128., 128.])),
    ("light_depth", "灯光深度", Number(1., -100., 100.)),
    ("ambient", "环境光", Number(0.25, 0., 2.)),
    ("diffuse", "漫反射", Number(0.75, 0., 2.)),
    ("specular", "镜面反射", Number(0., 0., 2.)),
    ("sharpness", "高光锐度", Number(10., 0., 100.)),
];
pub(super) fn define_properties(
    bag: &mut PropertyBag,
    kind: &EffectType,
    group: &str,
    fields: &[Field],
) {
    for (key, label, control) in fields.iter().copied().chain(SCENE) {
        let (value, min, max, step) = match control {
            Number(value, min, max) => (
                PropertyValue::Float(value),
                Some(min),
                Some(max),
                Some(0.01),
            ),
            Count(value, max) => (PropertyValue::Int(value), Some(1.), Some(max), Some(1.)),
            Angle(v) => (PropertyValue::Float(v), None, None, Some(0.1)),
            Point(value) => (PropertyValue::Vec2(value.into()), None, None, None),
            Toggle => (PropertyValue::Bool(false), None, None, None),
            Tint => (
                PropertyValue::Color(Color { r: 1., g: 1., b: 1., a: 1. }),
                None,
                None,
                None,
            ),
            Source => (
                PropertyValue::VisualSource(VisualSourceReference::Unbound),
                None,
                None,
                None,
            ),
            Menu(options) => {
                define_builtin_enum_property(
                    bag,
                    kind,
                    key,
                    group,
                    label,
                    options[0].0,
                    options
                        .iter()
                        .map(|&(option, name)| {
                            ParameterEnumOption::new(
                                option,
                                name,
                                format!(
                                    "mondrian.effect.{}.{key}.{option}",
                                    kind.property_namespace()
                                ),
                            )
                        })
                        .collect(),
                );
                continue;
            }
        };
        define_builtin_property(bag, kind, key, group, label, value, min, max, step);
    }
}

pub(super) const ORDERS: [CardOrder; 6] = [
    CardOrder::Abc,
    CardOrder::Acb,
    CardOrder::Bac,
    CardOrder::Bca,
    CardOrder::Cab,
    CardOrder::Cba,
];

pub(super) type Schema = BTreeMap<&'static str, (ParameterId, Control)>;
pub(super) fn schema(kind: &EffectType, fields: &[Field]) -> Schema {
    fields
        .iter()
        .copied()
        .chain(SCENE)
        .map(|(key, _, control)| (key, (builtin_parameter_id(kind, key), control)))
        .collect()
}
pub(super) struct Frame<'a> {
    pub ids: &'a Schema,
    pub effect: &'a EffectNode,
    pub time: TimelineTime,
}
impl Frame<'_> {
    pub fn invalid(&self, key: &str) -> EffectGraphBuildError {
        EffectGraphBuildError::InvalidAuthorState {
            effect_key: self.effect.effect_type.key(),
            effect_id: self.effect.id,
            reason: format!(
                "invalid {} parameter: {key}",
                if self.effect.effect_type == EffectType::CardField {
                    "card animation"
                } else {
                    "shatter"
                }
            ),
        }
    }
    fn read(&self, key: &str) -> Option<PropertyValue> {
        self.effect.evaluate_parameter(&self.ids[key].0, self.time)
    }
    pub fn number(&self, key: &str) -> Result<f32, EffectGraphBuildError> {
        match self.read(key) {
            Some(PropertyValue::Float(v)) if v.is_finite() => Ok(v),
            _ => Err(self.invalid(key)),
        }
    }
    pub fn count(&self, key: &str) -> Result<u32, EffectGraphBuildError> {
        match self.read(key) {
            Some(PropertyValue::Int(v)) => u32::try_from(v).map_err(|_| self.invalid(key)),
            _ => Err(self.invalid(key)),
        }
    }
    pub fn point(&self, key: &str) -> Result<[f32; 2], EffectGraphBuildError> {
        match self.read(key) {
            Some(PropertyValue::Vec2(v)) => Ok(v.to_array()),
            _ => Err(self.invalid(key)),
        }
    }
    pub fn toggle(&self, key: &str) -> Result<bool, EffectGraphBuildError> {
        match self.read(key) {
            Some(PropertyValue::Bool(v)) => Ok(v),
            _ => Err(self.invalid(key)),
        }
    }
    pub fn color(&self, key: &str) -> Result<[f32; 4], EffectGraphBuildError> {
        match self.read(key) {
            Some(PropertyValue::Color(Color { r, g, b, a })) => Ok([r, g, b, a]),
            _ => Err(self.invalid(key)),
        }
    }
    pub fn choose(&self, key: &str) -> Result<usize, EffectGraphBuildError> {
        let (id, Menu(options)) = &self.ids[key] else {
            return Err(self.invalid(key));
        };
        let selected = self.effect.evaluate_enum_parameter(id, self.time);
        options
            .iter()
            .position(|o| Some(o.0) == selected.as_deref())
            .ok_or_else(|| self.invalid(key))
    }

    pub fn scene(&self) -> Result<(CardCamera, CardLighting), EffectGraphBuildError> {
        let order = self.choose("camera_order")?;
        Ok((
            CardCamera {
                projection: [
                    CardProjection::Perspective,
                    CardProjection::Orthographic,
                    CardProjection::CornerPin,
                ][self.choose("camera_system")?],
                rotation: [
                    self.number("camera_x")?,
                    self.number("camera_y")?,
                    self.number("camera_z")?,
                ],
                position: self.point("camera_position")?,
                distance: self.number("camera_z_position")?,
                focal_length: self.number("camera_focal")?,
                order: ORDERS[order % 6],
                translate_first: order >= 6,
                corners: [
                    self.point("upper_left")?,
                    self.point("upper_right")?,
                    self.point("lower_left")?,
                    self.point("lower_right")?,
                ],
                auto_focal: self.toggle("auto_focal")?,
                corner_focal: self.number("corner_focal")?,
            },
            CardLighting {
                kind: [CardLight::Parallel, CardLight::Point, CardLight::Unlit]
                    [self.choose("light_type")?],
                intensity: self.number("light_intensity")?,
                color: self.color("light_color")?,
                position: self.point("light_position")?,
                depth: self.number("light_depth")?,
                ambient: self.number("ambient")?,
                diffuse: self.number("diffuse")?,
                specular: self.number("specular")?,
                sharpness: self.number("sharpness")?,
            },
        ))
    }
}
