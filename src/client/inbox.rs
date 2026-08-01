//! Per-connection buffering, so one federated server cannot stall the rest.
//!
//! A client federating N servers reads from all of them. Without a per-server
//! bound, one machine rendering a fast-scrolling build log would monopolise the
//! client and the others would visibly lag — the failure the plan calls
//! amplification.
//!
//! The policy mirrors the server's own writer queue
//! (`ClientWriterQueue`): control messages queue and are never dropped, while
//! renders occupy a **single slot** where the newest replaces the oldest. That
//! is correct rather than merely cheap — an unrendered frame is already stale,
//! so coalescing loses nothing a user could have seen, while dropping a
//! clipboard write or a shutdown notice would lose something real.

use std::collections::VecDeque;

use crate::protocol::ServerMessage;

/// Whether a message can be superseded or must be delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageClass {
    /// A picture of a pane. Superseded by the next one.
    Render,
    /// Everything else. Dropping it would lose information.
    Control,
}

pub fn classify(message: &ServerMessage) -> MessageClass {
    match message {
        ServerMessage::Frame(_) | ServerMessage::Terminal(_) | ServerMessage::Graphics { .. } => {
            MessageClass::Render
        }
        _ => MessageClass::Control,
    }
}

/// How a connection is coping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(test)]
pub enum ConnectionHealth {
    Healthy,
    /// Renders are arriving faster than they are consumed. Normal under load,
    /// and self-correcting, because coalescing bounds the cost.
    CoalescingRenders,
    /// Control messages are backing up past the limit. Not self-correcting:
    /// they cannot be dropped, so this is the state that needs reporting.
    ControlBacklog,
}

/// One server's pending messages.
#[derive(Debug)]
pub struct ConnectionInbox {
    control: VecDeque<ServerMessage>,
    render: Option<ServerMessage>,
    #[cfg(test)]
    control_limit: usize,
    #[cfg(test)]
    coalesced_renders: u64,
    #[cfg(test)]
    peak_control: usize,
}

impl ConnectionInbox {
    pub fn new(control_limit: usize) -> Self {
        #[cfg(not(test))]
        let _ = control_limit;
        Self {
            control: VecDeque::new(),
            render: None,
            #[cfg(test)]
            control_limit,
            #[cfg(test)]
            coalesced_renders: 0,
            #[cfg(test)]
            peak_control: 0,
        }
    }

    /// Accepts a message, superseding a pending render if this is one.
    pub fn accept(&mut self, message: ServerMessage) {
        match classify(&message) {
            MessageClass::Render => {
                if self.render.replace(message).is_some() {
                    #[cfg(test)]
                    {
                        self.coalesced_renders += 1;
                    }
                }
            }
            MessageClass::Control => {
                self.control.push_back(message);
                #[cfg(test)]
                {
                    self.peak_control = self.peak_control.max(self.control.len());
                }
            }
        }
    }

    /// Takes the next message to process, control first.
    ///
    /// Control wins so a shutdown or a focus change is not stuck behind frames
    /// that are about to be superseded anyway.
    pub fn next(&mut self) -> Option<ServerMessage> {
        if let Some(message) = self.control.pop_front() {
            return Some(message);
        }
        self.render.take()
    }

    #[cfg(test)]
    pub fn health(&self) -> ConnectionHealth {
        if self.control.len() > self.control_limit {
            ConnectionHealth::ControlBacklog
        } else if self.render.is_some() {
            ConnectionHealth::CoalescingRenders
        } else {
            ConnectionHealth::Healthy
        }
    }

    /// How many frames were superseded before anyone looked at them.
    #[cfg(test)]
    pub fn coalesced_renders(&self) -> u64 {
        self.coalesced_renders
    }

    #[cfg(test)]
    pub fn pending_control(&self) -> usize {
        self.control.len()
    }

    #[cfg(test)]
    pub fn has_pending_render(&self) -> bool {
        self.render.is_some()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.control.is_empty() && self.render.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{FrameData, NotifyKind};

    fn frame(width: u16) -> ServerMessage {
        ServerMessage::Frame(FrameData {
            cells: Vec::new(),
            width,
            height: 0,
            cursor: None,
            hyperlinks: Vec::new(),
            graphics: Vec::new(),
        })
    }

    fn control(message: &str) -> ServerMessage {
        ServerMessage::Notify {
            kind: NotifyKind::Toast,
            message: message.to_owned(),
            body: None,
        }
    }

    fn inbox() -> ConnectionInbox {
        ConnectionInbox::new(8)
    }

    /// A frame nobody has looked at yet is already stale, so replacing it loses
    /// nothing — and it is what keeps a flooding server bounded.
    #[test]
    fn renders_coalesce_to_the_newest() {
        let mut inbox = inbox();
        for width in 1..=5 {
            inbox.accept(frame(width));
        }
        assert_eq!(inbox.coalesced_renders(), 4);

        match inbox.next() {
            Some(ServerMessage::Frame(data)) => {
                assert_eq!(data.width, 5, "the newest frame survives")
            }
            other => panic!("expected the newest frame, got {other:?}"),
        }
        assert!(inbox.is_empty(), "only one frame was ever held");
    }

    /// The distinction the whole module rests on: renders are droppable,
    /// control is not.
    #[test]
    fn control_messages_are_never_dropped_under_render_pressure() {
        let mut inbox = inbox();
        inbox.accept(control("first"));
        for width in 1..=100 {
            inbox.accept(frame(width));
        }
        inbox.accept(control("second"));

        assert_eq!(inbox.pending_control(), 2, "no control message was lost");
        assert_eq!(inbox.coalesced_renders(), 99);
    }

    /// A shutdown must not sit behind frames that are about to be superseded.
    #[test]
    fn control_is_delivered_before_pending_renders() {
        let mut inbox = inbox();
        inbox.accept(frame(1));
        inbox.accept(control("urgent"));

        match inbox.next() {
            Some(ServerMessage::Notify { message, .. }) => assert_eq!(message, "urgent"),
            other => panic!("control should come first, got {other:?}"),
        }
        assert!(matches!(inbox.next(), Some(ServerMessage::Frame(_))));
        assert!(inbox.next().is_none());
    }

    #[test]
    fn classification_matches_what_can_be_superseded() {
        assert_eq!(classify(&frame(1)), MessageClass::Render);
        assert_eq!(
            classify(&ServerMessage::Graphics { bytes: vec![] }),
            MessageClass::Render
        );
        assert_eq!(classify(&control("x")), MessageClass::Control);
        assert_eq!(
            classify(&ServerMessage::ServerShutdown { reason: None }),
            MessageClass::Control
        );
        assert_eq!(
            classify(&ServerMessage::Clipboard { data: "x".into() }),
            MessageClass::Control,
            "a clipboard write is not a picture and cannot be skipped"
        );
    }

    /// Render pressure is self-correcting and unremarkable; a control backlog
    /// is not, because those cannot be dropped. Only the second is worth
    /// surfacing.
    #[test]
    fn only_a_control_backlog_is_reported_as_trouble() {
        let mut inbox = ConnectionInbox::new(2);
        assert_eq!(inbox.health(), ConnectionHealth::Healthy);

        for width in 1..=50 {
            inbox.accept(frame(width));
        }
        assert_eq!(
            inbox.health(),
            ConnectionHealth::CoalescingRenders,
            "a flood of frames is bounded, so it is not trouble"
        );

        for index in 0..3 {
            inbox.accept(control(&format!("c{index}")));
        }
        assert_eq!(inbox.health(), ConnectionHealth::ControlBacklog);
    }

    /// The amplification failure this exists to prevent: one server flooding
    /// must leave every other connection untouched.
    #[test]
    fn a_flooding_connection_does_not_affect_another() {
        let mut noisy = inbox();
        let mut quiet = inbox();

        for width in 1..=10_000 {
            noisy.accept(frame(width));
        }
        quiet.accept(control("still fine"));

        assert_eq!(noisy.coalesced_renders(), 9_999);
        assert!(
            noisy.pending_control() == 0 && noisy.has_pending_render(),
            "the flood stayed bounded to one slot"
        );
        assert_eq!(quiet.pending_control(), 1);
        assert_eq!(quiet.health(), ConnectionHealth::Healthy);
    }

    #[test]
    fn draining_returns_nothing_once_empty() {
        let mut inbox = inbox();
        assert!(inbox.next().is_none());
        inbox.accept(frame(1));
        assert!(inbox.next().is_some());
        assert!(inbox.next().is_none());
        assert_eq!(inbox.health(), ConnectionHealth::Healthy);
    }
}
