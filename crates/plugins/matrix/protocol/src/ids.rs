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
