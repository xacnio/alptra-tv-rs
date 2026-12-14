//! A movie channel's synthetic stream address, `movies://channel/ID`: an ordinary manual channel row
//! whose address this parses, as a playlist channel's `youtube://playlist/ID` is.

const PREFIX: &str = "movies://channel/";

pub fn channel_address(channel_id: &str) -> String {
    format!("{PREFIX}{channel_id}")
}

/// The channel id an address names; None where it is no movie channel's.
pub fn stream_channel(address: &str) -> Option<String> {
    let head = address.get(..PREFIX.len())?;
    if !head.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let id = address[PREFIX.len()..].trim_matches('/');
    (!id.is_empty()).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_its_own_addresses() {
        assert_eq!(stream_channel(&channel_address("abc")), Some("abc".into()));
        assert_eq!(stream_channel("MOVIES://Channel/x/"), Some("x".into()));
        assert_eq!(stream_channel("movies://channel//"), None);
        assert_eq!(stream_channel("youtube://playlist/x"), None);
        assert_eq!(stream_channel("m"), None);
    }
}
