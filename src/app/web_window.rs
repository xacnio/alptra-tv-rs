//! A small browser window of the app's own, for Google's pages. Its profile is a folder of the app's, never a
//! browser's, so the cookies kept from it are only ones made inside the app.

#[cfg(windows)]
#[path = "web_window_win.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "web_window_unix.rs"]
mod imp;
pub use imp::WebWindow;

/// What the window tells the app.
#[derive(Debug)]
pub enum WebEvent {
    Navigated { url: String, ok: bool },
    Closed,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct WebCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires: f64,
    pub http_only: bool,
    pub secure: bool,
    pub session: bool,
}

pub struct Options<'a> {
    pub title: &'a str,
    pub said: &'a str,
    /// The page's size in pixels at 100%.
    pub width: i32,
    pub height: i32,
    pub dark: bool,
    pub profile: std::path::PathBuf,
    pub url: String,
    /// The profile's cookies cleared before the first page.
    pub fresh: bool,
}

/// The cookies as a Netscape file, as yt-dlp reads them.
pub fn netscape_cookies(cookies: &[WebCookie]) -> String {
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    for cookie in cookies {
        let expires = if cookie.session { 0 } else { cookie.expires.max(0.) as i64 };
        out.push_str(&format!(
            "{}{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            if cookie.http_only { "#HttpOnly_" } else { "" },
            cookie.domain,
            if cookie.domain.starts_with('.') { "TRUE" } else { "FALSE" },
            cookie.path,
            if cookie.secure { "TRUE" } else { "FALSE" },
            expires,
            cookie.name,
            cookie.value,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_written_as_netscape_lines() {
        let cookie = WebCookie {
            name: "SID".into(),
            value: "v".into(),
            domain: ".google.com".into(),
            path: "/".into(),
            expires: 1_900_000_000.5,
            http_only: true,
            secure: true,
            session: false,
        };
        let text = netscape_cookies(&[cookie]);
        assert_eq!(text, "# Netscape HTTP Cookie File\n#HttpOnly_.google.com\tTRUE\t/\tTRUE\t1900000000\tSID\tv\n");
    }
}
