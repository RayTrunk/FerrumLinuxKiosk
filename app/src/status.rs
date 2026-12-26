//! The status screen: device ID, addresses and what is going on.
use crate::net::Link;
use crate::page::State;

const STYLE: &str = include_str!("status.css");
const MARK: &str = include_str!("mark.svg");

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub fn from_locale(locale: &str) -> Self {
        if locale.starts_with("de") {
            Lang::De
        } else {
            Lang::En
        }
    }
}

pub struct View<'a> {
    pub lang: Lang,
    pub device_id: &'a str,
    pub links: &'a [Link],
    pub state: &'a State,
    pub online: bool,
    pub url: Option<&'a str>,
    pub retry_in: Option<u64>,
}

/// Host and port only, the full address may contain access tokens.
pub fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.rsplit('@').next().unwrap_or("")
}

/// The part that changes, set as content of `<main>`.
pub fn body(v: &View) -> String {
    let t = |de: &'static str, en: &'static str| if v.lang == Lang::De { de } else { en };
    let mut links = String::new();
    for link in v.links {
        let kind = if link.wireless { t("WLAN", "Wi-Fi") } else { "LAN" };
        let address = link.address.as_deref().unwrap_or(t("nicht verbunden", "not connected"));
        links += &format!("<div><dt>{kind}</dt><dd>{}</dd></div>", escape(address));
    }
    let host = escape(host(v.url.unwrap_or("")));
    let (class, title, text) = match v.state {
        State::None => (
            "",
            t("Keine Seite eingerichtet", "No page configured"),
            t(
                "Einstellungen öffnen: Strg+Alt+S drücken oder die Ecke oben links 5 Sekunden halten.",
                "Open the settings: press Ctrl+Alt+S or hold the top left corner for 5 seconds.",
            )
            .to_string(),
        ),
        State::Unreachable(_) if !v.online => (
            "warn",
            t("Kein Netzwerk", "No network connection"),
            t(
                "Netzwerkkabel und Router prüfen. Die Seite öffnet sich von selbst, sobald die Verbindung steht.",
                "Check the network cable and the router. The page opens by itself once the connection is back.",
            )
            .to_string(),
        ),
        State::Unreachable(error) => {
            let reason = match (error.as_str(), v.lang) {
                ("NameNotResolved", Lang::De) => format!("{host} ist im Netzwerk nicht bekannt."),
                ("NameNotResolved", Lang::En) => format!("{host} is not known on the network."),
                ("Insecure", Lang::De) => {
                    format!("Keine sichere Verbindung zu {host} möglich. Zertifikat und Uhrzeit prüfen.")
                }
                ("Insecure", Lang::En) => format!("No secure connection to {host}. Check its certificate and the system time."),
                (code, Lang::De) if code.starts_with("HTTP ") => format!("{host} meldet einen Fehler ({}).", escape(code)),
                (code, Lang::En) if code.starts_with("HTTP ") => format!("{host} reports an error ({}).", escape(code)),
                (_, Lang::De) => format!("{host} antwortet nicht."),
                (_, Lang::En) => format!("{host} does not answer."),
            };
            let retry = match (v.retry_in, v.lang) {
                (Some(s), Lang::De) => format!(" Nächster Versuch in <span>{s}</span> Sekunden."),
                (Some(s), Lang::En) => format!(" Next attempt in <span>{s}</span> seconds."),
                (None, Lang::De) => " Neuer Versuch läuft.".into(),
                (None, Lang::En) => " Trying again.".into(),
            };
            ("warn", t("Seite nicht erreichbar", "Page not reachable"), reason + &retry)
        }
        State::Connecting | State::Ok => ("", t("Verbindung wird aufgebaut", "Connecting"), host),
    };
    format!(
        "<div class=\"mark\">{MARK}<b>FLK</b><small>Ferrum Linux Kiosk</small></div>\
         <div><div class=\"serial\">{}</div><dl>{links}</dl><h1 class=\"{class}\">{title}</h1><p>{text}</p></div>",
        escape(v.device_id)
    )
}

/// The whole document.
pub fn document(v: &View) -> String {
    let lang = if v.lang == Lang::De { "de" } else { "en" };
    format!(
        "<!DOCTYPE html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><title>FLK</title><style>{STYLE}</style></head><body><main>{}</main></body></html>",
        body(v)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn view<'a>(state: &'a State, links: &'a [Link]) -> View<'a> {
        View {
            lang: Lang::En,
            device_id: "FLK-A1B2C3",
            links,
            state,
            online: true,
            url: Some("https://u:p@signs.example.com:8443/view?token=secret"),
            retry_in: Some(30),
        }
    }

    #[test]
    fn language_follows_the_locale() {
        assert_eq!(Lang::from_locale("de_DE.UTF-8"), Lang::De);
        assert_eq!(Lang::from_locale("en_US.UTF-8"), Lang::En);
        assert_eq!(Lang::from_locale(""), Lang::En);
    }

    #[test]
    fn host_never_contains_credentials_or_path() {
        assert_eq!(
            host("https://u:p@signs.example.com:8443/view?token=secret"),
            "signs.example.com:8443"
        );
        assert_eq!(host("http://10.0.0.5"), "10.0.0.5");
        assert_eq!(host("https://a.example?x=/b@c"), "a.example");
    }

    #[test]
    fn shows_id_and_addresses() {
        let links = [
            Link {
                wireless: false,
                address: Some("192.168.1.50".into()),
            },
            Link {
                wireless: true,
                address: None,
            },
        ];
        let html = body(&view(&State::None, &links));
        for part in ["FLK-A1B2C3", "LAN", "192.168.1.50", "Wi-Fi", "not connected", "No page configured"] {
            assert!(html.contains(part), "{part}");
        }
    }

    #[test]
    fn names_the_problem_without_leaking_the_address() {
        let state = State::Unreachable("ConnectionRefused".into());
        let html = body(&view(&state, &[]));
        assert!(html.contains("Page not reachable") && html.contains("signs.example.com:8443") && html.contains(">30<"));
        assert!(!html.contains("secret") && !html.contains("u:p"));
        let html = body(&View {
            online: false,
            ..view(&state, &[])
        });
        assert!(html.contains("No network connection") && !html.contains("Page not reachable"));
    }

    #[test]
    fn escapes_everything_from_outside() {
        let v = View {
            device_id: "<img src=x>",
            url: Some("https://a\"><script>/"),
            ..view(&State::Connecting, &[])
        };
        let html = body(&v);
        assert!(!html.contains("<img") && !html.contains("<script"));
    }

    #[test]
    fn the_document_needs_nothing_from_the_network() {
        let html = document(&view(&State::None, &[]));
        assert!(html.starts_with("<!DOCTYPE html>") && html.contains("lang=\"en\""));
        assert!(!html.contains("src=") && !html.contains("url(h") && !html.contains("border-radius"));
        assert!(!html.contains("Trunk"), "the copyright line belongs to the settings screen");
    }
}
