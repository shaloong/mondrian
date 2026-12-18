use std::path::Path;

pub(crate) const STEPPE_PLUGIN_ID: &str = "org.mondrian.compat.sidechain-switch";

pub(crate) fn write_steppe_script(path: &Path, with_sidechain: bool) -> std::io::Result<()> {
    use std::fs::{self, FileTimes, OpenOptions};
    use std::io::Write;
    use std::time::Duration;

    fs::create_dir_all(path.parent().expect("script parent"))?;
    let previous = fs::metadata(path).and_then(|metadata| metadata.modified()).ok();
    let staged = path.with_extension("staged");
    let mut file = OpenOptions::new().write(true).create_new(true).open(&staged)?;
    let (port, mix) = if with_sidechain {
        (", .sidechain = true", "io[c][i] += io.sidechain(c)[i];")
    } else {
        ("", "")
    };
    write!(
        file,
        r#"#include <supple/script.h>
struct RouteControl : Effect {{
    static constexpr Info info = {{.name = "Route Control",
        .id = "{STEPPE_PLUGIN_ID}", .channels = {{2}}{port}}};
    Param trim = decibels("Trim", -12.0, 12.0, 0.0);
    void process(Block& io) {{
        for (int c = 0; c < io.channels; ++c) {{
            for (int i = 0; i < io.frames; ++i) {{
                io[c][i] *= 0.5 * dbToGain(trim.at(i));
                {mix}
            }}
        }}
    }}
}};
"#,
    )?;
    if let Some(previous) = previous {
        file.set_times(FileTimes::new().set_modified(previous + Duration::from_secs(2)))?;
    }
    drop(file);
    fs::rename(staged, path)
}
