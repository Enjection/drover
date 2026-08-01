//! Trust boundary for data supplied by federated servers.

use serde::de::DeserializeOwned;
use serde::Serialize;

const MAX_REMOTE_TEXT_CHARS: usize = 512;

pub fn sanitize_text(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_REMOTE_TEXT_CHARS)
        .collect()
}

pub fn sanitize_schema<T>(value: T) -> T
where
    T: Serialize + DeserializeOwned,
{
    let Ok(mut json) = serde_json::to_value(&value) else {
        return value;
    };
    sanitize_json(&mut json);
    serde_json::from_value(json).unwrap_or(value)
}

fn sanitize_json(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = sanitize_text(text),
        serde_json::Value::Array(values) => values.iter_mut().for_each(sanitize_json),
        serde_json::Value::Object(values) => values.values_mut().for_each(sanitize_json),
        _ => {}
    }
}

pub fn sanitize_server_message(
    mut message: crate::protocol::ServerMessage,
) -> crate::protocol::ServerMessage {
    use crate::protocol::ServerMessage;
    match &mut message {
        ServerMessage::Frame(frame) => {
            for cell in &mut frame.cells {
                cell.symbol = sanitize_text(&cell.symbol);
            }
            frame
                .hyperlinks
                .iter_mut()
                .for_each(|link| *link = sanitize_text(link));
        }
        ServerMessage::Notify { message, body, .. } => {
            *message = sanitize_text(message);
            if let Some(body) = body {
                *body = sanitize_text(body);
            }
        }
        ServerMessage::WindowTitle { title } => {
            if let Some(title) = title {
                *title = sanitize_text(title);
            }
        }
        ServerMessage::ConfigDiagnostic { diagnostic } => {
            if let Some(diagnostic) = diagnostic {
                *diagnostic = sanitize_text(diagnostic);
            }
        }
        ServerMessage::ServerShutdown { reason } => {
            if let Some(reason) = reason {
                *reason = sanitize_text(reason);
            }
        }
        ServerMessage::Welcome { .. }
        | ServerMessage::Terminal(_)
        | ServerMessage::Graphics { .. }
        | ServerMessage::Clipboard { .. }
        | ServerMessage::ReloadSoundConfig
        | ServerMessage::MouseCapture { .. }
        | ServerMessage::KittyKeyboardReportAll { .. }
        | ServerMessage::PrefixInputSource { .. }
        | ServerMessage::PaneCursor { .. } => {}
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_sequences_are_removed_and_remote_text_is_bounded() {
        let malicious = format!("safe\x1b[2J\r\n{}", "x".repeat(10_000));
        let clean = sanitize_text(&malicious);
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\r'));
        assert!(!clean.contains('\n'));
        assert_eq!(clean.chars().count(), MAX_REMOTE_TEXT_CHARS);
        assert!(clean.starts_with("safe[2J"));
    }
}
