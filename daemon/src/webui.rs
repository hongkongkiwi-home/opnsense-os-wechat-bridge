//! `/ui` — the embedded single-file web UI (§Task 3.2: token prompt, QR
//! panel, status, recent events via SSE; zero external/CDN dependencies).

/// The full HTML document (include_str! keeps it a compile-time asset).
pub fn html() -> &'static str {
    include_str!("webui.html")
}

#[cfg(test)]
mod tests {
    #[test]
    fn say_helper_never_interpolates_innerhtml() {
        // The say() helper renders untrusted text via textContent — it
        // must not interpolate into innerHTML (review finding 6).
        let html = crate::webui::html();
        let say_start = html.find("const say").expect("say helper present");
        let say_line = html[say_start..]
            .lines()
            .next()
            .expect("say first line");
        assert!(!say_line.contains("innerHTML"), "say line: {say_line}");
        let body_end = say_start + html[say_start..].find("};").expect("say body end");
        let body = &html[say_start..body_end];
        assert!(body.contains("textContent"), "say uses textContent");
        assert!(!body.contains("innerHTML"), "no innerHTML in say body");
    }
}
