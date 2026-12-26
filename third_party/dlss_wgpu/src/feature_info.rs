use crate::nvsdk_ngx::*;
use std::{
    env,
    ffi::{CStr, CString, OsStr, c_char},
    ptr,
};
use uuid::Uuid;

pub fn with_feature_info<F, T>(project_id: Uuid, feature_id: NVSDK_NGX_Feature, callback: F) -> T
where
    F: FnOnce(&NVSDK_NGX_FeatureDiscoveryInfo) -> T,
{
    let project_id = CString::new(project_id.to_string()).unwrap();
    let engine_version = CString::new(env!("CARGO_PKG_VERSION")).unwrap();
    let data_path = os_str_to_wchar(env::temp_dir().as_os_str());

    let logging = env::var_os("PZ_NGX_LOG").is_some();
    let shared_library_paths = get_shared_library_paths();
    let shared_library_path_pointers = shared_library_paths
        .iter()
        .map(Vec::as_ptr)
        .collect::<Vec<_>>();

    let feature_info_common = NVSDK_NGX_FeatureCommonInfo {
        PathListInfo: NVSDK_NGX_PathListInfo {
            Path: shared_library_path_pointers.as_ptr(),
            Length: shared_library_paths.len() as u32,
        },
        InternalData: ptr::null_mut(),
        LoggingInfo: NVSDK_NGX_LoggingInfo {
            LoggingCallback: logging.then_some(log),
            MinimumLoggingLevel: if logging {
                NVSDK_NGX_Logging_Level_NVSDK_NGX_LOGGING_LEVEL_ON
            } else {
                NVSDK_NGX_Logging_Level_NVSDK_NGX_LOGGING_LEVEL_OFF
            },
            DisableOtherLoggingSinks: false,
        },
    };

    let feature_info = NVSDK_NGX_FeatureDiscoveryInfo {
        SDKVersion: NVSDK_NGX_Version_NVSDK_NGX_Version_API,
        FeatureID: feature_id,
        Identifier: NVSDK_NGX_Application_Identifier {
            IdentifierType: NVSDK_NGX_Application_Identifier_Type_NVSDK_NGX_Application_Identifier_Type_Project_Id,
            v: NVSDK_NGX_Application_Identifier_v {
                ProjectDesc: NVSDK_NGX_ProjectIdDescription {
                    ProjectId: project_id.as_ptr(),
                    EngineType: NVSDK_NGX_EngineType_NVSDK_NGX_ENGINE_TYPE_CUSTOM,
                    EngineVersion: engine_version.as_ptr(),
                },
            },
        },
        ApplicationDataPath: data_path.as_ptr(),
        FeatureInfo: &feature_info_common,
    };

    (callback)(&feature_info)
}

/// The program's own folder, where `nvngx_dlss.dll` is.
fn get_shared_library_paths() -> Vec<Vec<wchar_t>> {
    let program = env::current_exe().ok();
    let folder = program.as_ref().and_then(|p| p.parent());
    folder.iter().map(|f| os_str_to_wchar(f.as_os_str())).collect()
}

/// Passes on what NVIDIA's libraries log.
unsafe extern "C" fn log(message: *const c_char, _: NVSDK_NGX_Logging_Level, _: NVSDK_NGX_Feature) {
    if !message.is_null() {
        eprintln!("NGX: {}", unsafe { CStr::from_ptr(message) }.to_string_lossy().trim_end());
    }
}

#[cfg(target_os = "windows")]
fn os_str_to_wchar(s: &OsStr) -> Vec<wchar_t> {
    use std::os::windows::ffi::OsStrExt;

    s.encode_wide().chain([0]).map(|c| c as wchar_t).collect()
}

#[cfg(not(target_os = "windows"))]
fn os_str_to_wchar(s: &OsStr) -> Vec<wchar_t> {
    s.to_str()
        .unwrap_or("")
        .chars()
        .chain([0 as char])
        .map(|c| c as wchar_t)
        .collect()
}
