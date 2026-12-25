//! 无 Tauri handle 的 per-app data 目录解析。
//!
//! 统一委托给 `kivio_host_core::app_identity`,确保桌面宿主与独立宿主/领域 crate 共用唯一身份与目录权威。

pub use kivio_host_core::{
    app_data_dir, oauth_service, product_name, set_app_data_dir_override, user_home_name,
    APP_IDENTIFIER,
};

pub const fn is_dev() -> bool {
    kivio_host_core::is_dev_channel()
}

const fn const_str_eq(lhs: &str, rhs: &str) -> bool {
    let lhs = lhs.as_bytes();
    let rhs = rhs.as_bytes();
    if lhs.len() != rhs.len() {
        return false;
    }
    let mut idx = 0;
    while idx < lhs.len() {
        if lhs[idx] != rhs[idx] {
            return false;
        }
        idx += 1;
    }
    true
}

const _: () = assert!(const_str_eq(APP_IDENTIFIER, env!("KIVIO_APP_IDENTIFIER")));
const _: () = assert!(is_dev() == kivio_host_core::settings::is_dev_channel());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_identity_keeps_storage_credentials_and_defaults_in_one_channel() {
        let context = crate::app_context();
        let (identifier, name, home, service, dev) = match context.config().identifier.as_str() {
            "com.zmair.kivio.dev" => (
                "com.zmair.kivio.dev",
                "Kivio Dev",
                ".kivio-dev",
                "Kivio.Dev.ModelOAuth",
                true,
            ),
            "com.zmair.kivio.test" => (
                "com.zmair.kivio.test",
                "Kivio Test",
                ".kivio-test",
                "Kivio.Test.ModelOAuth",
                true,
            ),
            "com.zmair.kivio" => (
                "com.zmair.kivio",
                "Kivio Desktop",
                ".kivio",
                "Kivio.ModelOAuth",
                false,
            ),
            other => panic!("unexpected identity: {other}"),
        };
        assert_eq!(context.config().product_name.as_deref(), Some(name));
        assert_eq!(APP_IDENTIFIER, identifier);
        assert_eq!(is_dev(), dev);
        assert_eq!(is_dev(), kivio_host_core::settings::is_dev_channel());
        assert_eq!(product_name(), name);
        assert_eq!(user_home_name(), home);
        assert_eq!(oauth_service(), service);
        let base = directories::BaseDirs::new().unwrap();
        assert_eq!(app_data_dir().unwrap(), base.data_dir().join(identifier));
        assert_eq!(
            crate::skills::kivio_skills_dir().unwrap(),
            base.home_dir().join(home).join("skills")
        );
        let settings = crate::settings::sanitize_settings(crate::settings::Settings::default());
        assert_eq!(settings.auto_check_update, !dev);
        assert!(!settings.launch_at_startup);
        for hotkey in [&settings.chat_hotkey, &settings.close_chat_hotkey] {
            assert_eq!(hotkey.is_empty(), dev);
        }
        // Auxiliary screen tools default to unbound in both dev and release channels.
        for hotkey in [
            &settings.hotkey,
            &settings.screenshot_translation.hotkey,
            &settings.screenshot_translation.text_hotkey,
            &settings.screenshot_translation.replace_hotkey,
            &settings.screenshot_annotate.hotkey,
            &settings.lens.hotkey,
        ] {
            assert!(hotkey.is_empty());
        }
    }
}
