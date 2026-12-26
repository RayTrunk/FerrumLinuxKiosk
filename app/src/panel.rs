//! The settings screen. It is a window of its own, so that the page behind it can neither read nor operate it.
use crate::net::Link;
use crate::status::Lang;
use serde_json::json;

const HTML: &str = include_str!("panel.html");

/// The document. It talks to the session through the binding `flkAgent`.
pub fn document(lang: Lang, device_id: &str, links: &[Link]) -> String {
    let german = matches!(lang, Lang::De);
    let lang = if german { "de" } else { "en" };
    let links: Vec<_> = links
        .iter()
        .map(|link| {
            let name = match (link.wireless, german) {
                (false, _) => "LAN",
                (true, true) => "WLAN",
                (true, false) => "Wi-Fi",
            };
            let missing = if german { "nicht verbunden" } else { "not connected" };
            json!([name, link.address.as_deref().unwrap_or(missing)])
        })
        .collect();
    // "</script>" in a value would end the script.
    let device = json!({"id": device_id, "lang": lang, "links": links})
        .to_string()
        .replace('<', "\\u003c");
    HTML.replacen("/*LANG*/", lang, 1).replacen("/*DEVICE*/", &device, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_cannot_leave_the_script() {
        let html = document(Lang::De, "</script><b>", &[]);
        assert!(!html.contains("</script><b>"));
        assert!(html.contains("<html lang=\"de\">"));
        assert!(html.contains("(C) R. Trunk"));
        assert!(
            !html.contains("src=\"http") && !html.contains("url(http"),
            "nothing comes from the network"
        );
    }
}
