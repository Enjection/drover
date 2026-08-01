//! Keeps two servers' Kitty graphics images from displacing each other.
//!
//! Kitty image ids are a flat namespace in the terminal, and each server picks
//! them without knowing about the others. Federating two servers that both
//! transmit `i=7` means the second overwrites the first's image, and tearing
//! down one server's images deletes the other's too — the client's own teardown
//! drains a single global set (`clear_received_kitty_graphics`).
//!
//! So the client remaps: every `(handle, server-side id)` gets a distinct
//! client-side id, the bytes are rewritten on the way to the terminal, and
//! teardown for one server touches only the ids that server owns.

use std::collections::HashMap;

/// Assigns client-side Kitty image ids that cannot collide across servers.
#[derive(Debug, Default)]
pub struct GraphicsIdMap {
    forward: HashMap<(String, u32), u32>,
    reverse: HashMap<u32, (String, u32)>,
    next: u32,
}

impl GraphicsIdMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// The client-side id for one server's image, allocating on first sight.
    ///
    /// Stable: the same server re-transmitting the same id keeps the same
    /// client-side id, so a re-send updates the image rather than leaking a new
    /// one on every frame.
    pub fn local_id(&mut self, handle: &str, remote_id: u32) -> u32 {
        let key = (handle.to_owned(), remote_id);
        if let Some(local) = self.forward.get(&key) {
            return *local;
        }
        // Ids start at 1: Kitty treats 0 as "no id".
        self.next += 1;
        let local = self.next;
        self.forward.insert(key.clone(), local);
        self.reverse.insert(local, key);
        local
    }

    /// Which server an id belongs to, and what it is called there.
    #[cfg(test)]
    pub fn owner(&self, local_id: u32) -> Option<(&str, u32)> {
        self.reverse
            .get(&local_id)
            .map(|(handle, remote)| (handle.as_str(), *remote))
    }

    /// Drops one server's ids, returning those the terminal should delete.
    ///
    /// Scoped deliberately: draining everything is what makes one server's
    /// disconnect wipe another's images.
    pub fn forget_server(&mut self, handle: &str) -> Vec<u32> {
        let doomed: Vec<u32> = self
            .reverse
            .iter()
            .filter(|(_, (owner, _))| owner == handle)
            .map(|(local, _)| *local)
            .collect();
        for local in &doomed {
            if let Some(key) = self.reverse.remove(local) {
                self.forward.remove(&key);
            }
        }
        let mut doomed = doomed;
        doomed.sort_unstable();
        doomed
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.forward.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.forward.is_empty()
    }
}

/// Rewrites the image ids in a Kitty graphics byte stream to client-side ids.
///
/// Only the `i=` key inside each escape's header is touched; payloads and every
/// other key are copied through untouched, because this must not become a
/// general-purpose rewriter of a protocol it only partly understands.
pub fn remap_graphics_ids(bytes: &[u8], handle: &str, map: &mut GraphicsIdMap) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;

    while let Some(start) = find_subslice(&bytes[index..], b"\x1b_G") {
        let escape_start = index + start;
        let command_start = escape_start + 3;
        let Some(end) = find_subslice(&bytes[command_start..], b"\x1b\\") else {
            break;
        };
        let command_end = command_start + end;

        out.extend_from_slice(&bytes[index..command_start]);
        out.extend_from_slice(&rewrite_command(
            &bytes[command_start..command_end],
            handle,
            map,
        ));
        out.extend_from_slice(b"\x1b\\");
        index = command_end + 2;
    }

    out.extend_from_slice(&bytes[index..]);
    out
}

fn rewrite_command(command: &[u8], handle: &str, map: &mut GraphicsIdMap) -> Vec<u8> {
    let header_end = command
        .iter()
        .position(|byte| *byte == b';')
        .unwrap_or(command.len());
    let (header, payload) = command.split_at(header_end);

    let mut parts: Vec<Vec<u8>> = Vec::new();
    for part in header.split(|byte| *byte == b',') {
        match part
            .strip_prefix(b"i=")
            .and_then(|value| std::str::from_utf8(value).ok())
            .and_then(|text| text.parse::<u32>().ok())
        {
            Some(remote) => {
                let local = map.local_id(handle, remote);
                parts.push(format!("i={local}").into_bytes());
            }
            None => parts.push(part.to_vec()),
        }
    }

    let mut out = parts.join(&b","[..]).to_vec();
    out.extend_from_slice(payload);
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transmit(id: u32) -> Vec<u8> {
        format!("\x1b_Ga=T,f=100,i={id};payload\x1b\\").into_bytes()
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Criterion 13's graphics half: images from two servers must both survive.
    #[test]
    fn two_servers_using_the_same_id_get_distinct_client_ids() {
        let mut map = GraphicsIdMap::new();
        let work = map.local_id("work", 7);
        let box3 = map.local_id("box3", 7);
        assert_ne!(
            work, box3,
            "the second server's image must not displace the first's"
        );
        assert_eq!(map.owner(work), Some(("work", 7)));
        assert_eq!(map.owner(box3), Some(("box3", 7)));
    }

    /// A re-send must update the image, not leak a new id every frame.
    #[test]
    fn the_same_image_keeps_its_client_id() {
        let mut map = GraphicsIdMap::new();
        let first = map.local_id("work", 7);
        let second = map.local_id("work", 7);
        assert_eq!(first, second);
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn client_ids_never_use_zero() {
        let mut map = GraphicsIdMap::new();
        assert_ne!(map.local_id("work", 0), 0, "0 means 'no id' to Kitty");
    }

    /// The defect this exists for: tearing down one server must not delete
    /// another server's images.
    #[test]
    fn forgetting_one_server_leaves_the_others_images_alone() {
        let mut map = GraphicsIdMap::new();
        let work_a = map.local_id("work", 1);
        let work_b = map.local_id("work", 2);
        let box_a = map.local_id("box3", 1);

        let doomed = map.forget_server("work");
        assert_eq!(doomed, {
            let mut expected = vec![work_a, work_b];
            expected.sort_unstable();
            expected
        });
        assert!(
            !doomed.contains(&box_a),
            "another server's image must not be deleted"
        );
        assert_eq!(map.owner(box_a), Some(("box3", 1)));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn forgetting_an_unknown_server_deletes_nothing() {
        let mut map = GraphicsIdMap::new();
        map.local_id("work", 1);
        assert!(map.forget_server("nowhere").is_empty());
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn a_transmit_escape_has_its_id_rewritten() {
        let mut map = GraphicsIdMap::new();
        let out = remap_graphics_ids(&transmit(7), "work", &mut map);
        let local = map.local_id("work", 7);
        assert_eq!(
            text(&out),
            format!("\u{1b}_Ga=T,f=100,i={local};payload\u{1b}\\")
        );
    }

    /// Two streams that both say `i=7` must come out saying different things.
    #[test]
    fn identical_streams_from_two_servers_diverge_after_remapping() {
        let mut map = GraphicsIdMap::new();
        let from_work = remap_graphics_ids(&transmit(7), "work", &mut map);
        let from_box = remap_graphics_ids(&transmit(7), "box3", &mut map);
        assert_ne!(text(&from_work), text(&from_box));
    }

    /// Everything that is not an image id is copied through untouched — this
    /// must not become a partial reimplementation of the graphics protocol.
    #[test]
    fn other_keys_and_payloads_are_untouched() {
        let mut map = GraphicsIdMap::new();
        let input = b"\x1b_Ga=T,f=100,s=64,v=64,i=3,m=1;BASE64PAYLOAD==\x1b\\".to_vec();
        let out = text(&remap_graphics_ids(&input, "work", &mut map));
        for fragment in ["a=T", "f=100", "s=64", "v=64", "m=1", ";BASE64PAYLOAD=="] {
            assert!(out.contains(fragment), "lost {fragment:?} in {out:?}");
        }
    }

    #[test]
    fn text_around_and_between_escapes_survives() {
        let mut map = GraphicsIdMap::new();
        let mut input = b"before".to_vec();
        input.extend_from_slice(&transmit(1));
        input.extend_from_slice(b"middle");
        input.extend_from_slice(&transmit(2));
        input.extend_from_slice(b"after");

        let out = text(&remap_graphics_ids(&input, "work", &mut map));
        assert!(out.starts_with("before"), "{out:?}");
        assert!(out.contains("middle"), "{out:?}");
        assert!(out.ends_with("after"), "{out:?}");
        assert_eq!(map.len(), 2, "both images were seen");
    }

    #[test]
    fn a_stream_with_no_graphics_is_returned_unchanged() {
        let mut map = GraphicsIdMap::new();
        let input = b"just some terminal output\n".to_vec();
        assert_eq!(remap_graphics_ids(&input, "work", &mut map), input);
        assert!(map.is_empty());
    }

    /// A truncated escape must be passed through rather than swallowed; the
    /// rest of the stream may complete it later.
    #[test]
    fn an_unterminated_escape_is_not_dropped() {
        let mut map = GraphicsIdMap::new();
        let input = b"\x1b_Ga=T,i=5;partial".to_vec();
        assert_eq!(remap_graphics_ids(&input, "work", &mut map), input);
    }

    #[test]
    fn an_escape_without_an_id_is_left_alone() {
        let mut map = GraphicsIdMap::new();
        let input = b"\x1b_Ga=d,d=A;\x1b\\".to_vec();
        assert_eq!(remap_graphics_ids(&input, "work", &mut map), input);
        assert!(map.is_empty(), "nothing to remap means nothing allocated");
    }
}
