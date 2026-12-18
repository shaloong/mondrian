//! Internal implementation details - not part of public API

pub(crate) mod automation_input;
pub(crate) mod automation_output;
pub(crate) mod bounded_configuration_stream;
pub(crate) mod com_implementations;
pub(crate) mod data_exchange;
pub(crate) mod denormal;
mod editor_attachment;
pub(crate) mod host_storage;
pub(crate) mod module_info;
pub(crate) mod module_loader;
pub(crate) mod plugin_impl;
#[cfg(target_os = "linux")]
pub(crate) mod run_loop;
pub(crate) mod utils;

pub(crate) mod isolated_plugin_impl;

// Generated SDK DefaultEnumType follows the C++ ABI: signed on Windows,
// unsigned on Unix. VST3's explicit int32 fields still require the same bits.
#[cfg(target_os = "windows")]
type SdkEnumWord = i32;
#[cfg(not(target_os = "windows"))]
type SdkEnumWord = u32;

#[inline(always)]
pub(crate) const fn sdk_enum_i32(value: SdkEnumWord) -> i32 {
    i32::from_ne_bytes(value.to_ne_bytes())
}

#[cfg(test)]
mod enum_tests {
    use super::sdk_enum_i32;

    #[test]
    fn sdk_enum_words_preserve_explicit_signed_abi_bits() {
        #[cfg(target_os = "windows")]
        let cases = [
            (0, 0),
            (1, 1),
            (i32::MAX, i32::MAX),
            (i32::MIN, i32::MIN),
            (-1, -1),
        ];
        #[cfg(not(target_os = "windows"))]
        let cases = [
            (0, 0),
            (1, 1),
            (0x7fff_ffff, i32::MAX),
            (0x8000_0000, i32::MIN),
            (u32::MAX, -1),
        ];
        for (native, expected) in cases {
            assert_eq!(sdk_enum_i32(native), expected);
        }
    }
}
