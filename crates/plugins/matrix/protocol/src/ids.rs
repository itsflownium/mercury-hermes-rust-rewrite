//! Matrix identifier and media URI validation.

pub fn valid_user_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix('@') else {
        return false;
    };
    let Some((local, server)) = rest.split_once(':') else {
        return false;
    };
    !local.is_empty()
        && !server.is_empty()
        && id.len() <= 255
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub fn valid_room_id(id: &str) -> bool {
    id.starts_with('!')
        && id.len() > 1
        && id.len() <= 512
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub fn valid_event_id(id: &str) -> bool {
    id.starts_with('$')
        && id.len() > 1
        && id.len() <= 512
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub fn valid_device_id(id: &str) -> bool {
    !id.trim().is_empty()
        && id.len() <= 255
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Validate an `mxc://` media URI and return its server name and media ID.
pub fn parse_mxc_uri(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("mxc://")?;
    let (server, media) = rest.split_once('/')?;
    if server.is_empty()
        || media.is_empty()
        || media.contains('/')
        || server.len() > 255
        || media.len() > 512
    {
        return None;
    }
    if server
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '@' | '?' | '#'))
    {
        return None;
    }
    if media
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#'))
    {
        return None;
    }
    Some((server, media))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_ids_require_local_and_server() {
        assert!(valid_user_id("@alice:example.org"));
        for id in [
            "",
            "alice:example.org",
            "@:example.org",
            "@alice:",
            "@alice",
            "@a:b\x07",
            "@a :b",
            &format!("@a:{}", "s".repeat(256)),
        ] {
            assert!(!valid_user_id(id), "{id:?}");
        }
    }

    #[test]
    fn room_and_event_ids_require_prefix_and_bounds() {
        assert!(valid_room_id("!r:example.org"));
        assert!(!valid_room_id("r:example.org"));
        assert!(!valid_room_id("!"));
        assert!(!valid_room_id("!a b"));
        assert!(!valid_room_id("!a\x07"));
        assert!(!valid_room_id(&format!("!{}", "r".repeat(512))));

        assert!(valid_event_id("$e:example.org"));
        assert!(!valid_event_id("e:example.org"));
        assert!(!valid_event_id("$"));
        assert!(!valid_event_id("$a b"));
        assert!(!valid_event_id(&format!("${}", "e".repeat(512))));
    }

    #[test]
    fn device_ids_reject_blank_and_control() {
        assert!(valid_device_id("DEVICE"));
        for id in ["", "   ", "a\x07", "a b".as_ref(), &"d".repeat(256)] {
            assert!(!valid_device_id(id), "{id:?}");
        }
    }

    #[test]
    fn mxc_uris_split_server_and_media() {
        assert_eq!(
            parse_mxc_uri("mxc://example.org/media1"),
            Some(("example.org", "media1"))
        );
        for uri in [
            "https://example.org/media1",
            "mxc://example.org",
            "mxc:///media1",
            "mxc://example.org/",
            "mxc://example.org/a/b",
            "mxc://ex ample.org/m1",
            "mxc://ex\x07ample.org/m1",
            "mxc://ex@ample.org/m1",
            "mxc://ex?ample.org/m1",
            "mxc://ex#ample.org/m1",
            "mxc://example.org/m 1",
            "mxc://example.org/m?1",
            "mxc://example.org/m#1",
            &format!("mxc://{}/m1", "s".repeat(256)),
            &format!("mxc://example.org/{}", "m".repeat(513)),
        ] {
            assert_eq!(parse_mxc_uri(uri), None, "{uri:?}");
        }
    }
}
