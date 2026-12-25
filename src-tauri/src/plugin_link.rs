//! Public links select a catalog entry. They cannot select a device, supply a
//! package URL, change permissions, or execute any installation operation.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PluginLink(String);

impl PluginLink {
    pub(crate) fn parse(url: &str) -> Option<Self> {
        // Match the complete ASCII spelling and the registry's exact ID grammar.
        // Neither URL-decoding nor turning the incoming URL into a WebView URL is needed.
        let id = url.strip_prefix("kivio://plugins/")?;
        if id.len() > 64
            || !id.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        {
            return None;
        }
        Some(Self(id.to_owned()))
    }

    pub(crate) fn from_args(args: &[String]) -> Option<Self> {
        let [_, url] = args else { return None };
        Self::parse(url)
    }

    pub(crate) fn route(&self) -> String {
        format!("chat/settings?tab=plugins&pluginId={}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::PluginLink;

    #[test]
    fn selects_only_a_catalog_entry() {
        let args = [
            "Kivio Desktop".to_owned(),
            "kivio://plugins/github-2".to_owned(),
        ];
        assert_eq!(
            PluginLink::from_args(&args).unwrap().route(),
            "chat/settings?tab=plugins&pluginId=github-2"
        );
        let limit = format!("kivio://plugins/{}", "p".repeat(64));
        assert!(PluginLink::parse(&limit).is_some());
        assert!(PluginLink::parse(&(limit + "x")).is_none());
    }

    #[test]
    fn rejects_extra_arguments_and_untrusted_parameters() {
        let url = "kivio://plugins/github";
        assert!(PluginLink::from_args(&["kivio".into(), url.into(), "--force".into()]).is_none());
        assert!(PluginLink::from_args(&["kivio".into(), "--from-autostart".into()]).is_none());
        for input in [
            "https://plugins/github",
            "kivio://plugins",
            "kivio://plugins/",
            "kivio://other/plugins/github",
            "kivio://plugins@example.com/github",
            "kivio://plugins/github?action=install",
            "kivio://plugins/github#other",
            "kivio://plugins/github&device=x",
            "kivio://plugins/a/b",
            "kivio://plugins/-a",
            "kivio://plugins/a-",
            "kivio://plugins/a--b",
            "kivio://plugins/a%2fb",
            "kivio://plugins/GitHub",
            "kivio://plugins/github\n",
            "kivio://plugins/../github",
            "kivio://plugins/冒名",
        ] {
            assert!(PluginLink::parse(input).is_none(), "{input}");
        }
    }
}
