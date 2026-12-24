//! Hides AV1 from pages when the GPU cannot decode it.
use crate::config::Av1;

/// Runs before any script of the page.
pub const HIDE_AV1: &str = r#"(() => {
  const av1 = /av01|av1/i;
  const M = window.MediaSource;
  if (M) { const o = M.isTypeSupported; M.isTypeSupported = t => !av1.test(t) && o.call(M, t); }
  const c = navigator.mediaCapabilities;
  if (c) {
    const d = c.decodingInfo.bind(c);
    c.decodingInfo = q => av1.test((q && q.video && q.video.contentType) || '')
      ? Promise.resolve({ supported: false, smooth: false, powerEfficient: false, keySystemAccess: null }) : d(q);
  }
  const p = HTMLMediaElement.prototype, k = p.canPlayType;
  p.canPlayType = function (t) { return av1.test(t) ? '' : k.call(this, t); };
})()"#;

/// `vainfo` is the output of the tool of the same name, `None` if it failed.
pub fn hide_av1(setting: Av1, vainfo: Option<&str>) -> bool {
    match setting {
        Av1::On => false,
        Av1::Off => true,
        Av1::Auto => !vainfo.is_some_and(|text| text.lines().any(|l| l.contains("VAProfileAV1") && l.contains("VAEntrypointVLD"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_hardware_unless_set() {
        let with = "      VAProfileVP9Profile0            :\tVAEntrypointVLD\n      VAProfileAV1Profile0            :\tVAEntrypointVLD\n";
        let encode_only = "      VAProfileAV1Profile0            :\tVAEntrypointEncSliceLP\n";
        assert!(!hide_av1(Av1::Auto, Some(with)));
        assert!(hide_av1(Av1::Auto, Some(encode_only)));
        assert!(hide_av1(Av1::Auto, Some("      VAProfileVP9Profile0 : VAEntrypointVLD\n")));
        assert!(hide_av1(Av1::Auto, None));
        assert!(!hide_av1(Av1::On, None));
        assert!(hide_av1(Av1::Off, Some(with)));
    }
}
