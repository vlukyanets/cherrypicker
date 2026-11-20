//! Pasting text from the Wayland clipboard.

use std::os::fd::AsFd;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::{Connection, Proxy};

/// How long to wait for the app that owns the clipboard to hand the text over.
const TIMEOUT: Duration = Duration::from_secs(1);
/// More than any query; a huge selection is cut here instead of read whole.
const MAX_BYTES: usize = 64 * 1024;

/// Text types in order of preference: UTF-8 first.
const TEXT_TYPES: [&str; 5] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];

/// The MIME types an offer announced, collected as its `offer` events arrive.
#[derive(Debug, Default)]
pub struct OfferTypes(pub Mutex<Vec<String>>);

/// The text type to ask for among those offered.
pub fn choose_type(offered: &[String]) -> Option<&'static str> {
    TEXT_TYPES.into_iter().find(|wanted| offered.iter().any(|offered| offered == wanted))
}

/// The text as it can go into a one-line search field: line breaks and tabs become
/// spaces, other control characters go, surrounding blanks are trimmed.
pub fn clean(text: &str) -> String {
    let joined: String = text
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    joined.trim().to_string()
}

/// Reads the text of `offer`, or `None` when it has no text or the owner does not answer
/// within `TIMEOUT`.
pub fn read(conn: &Connection, offer: &WlDataOffer) -> Option<String> {
    let offered = offer.data::<OfferTypes>()?.0.lock().ok()?.clone();
    let mime = choose_type(&offered)?;
    let (reader, writer) = rustix::pipe::pipe_with(
        rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
    )
    .ok()?;
    offer.receive(mime.to_string(), writer.as_fd());
    // Our write end must be closed, or reading never sees EOF. The request carries a
    // duplicate of it, made when the message is sent, so close it after the flush.
    conn.flush().ok()?;
    drop(writer);

    let deadline = Instant::now() + TIMEOUT;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let timeout = rustix::event::Timespec {
            tv_sec: left.as_secs() as i64,
            tv_nsec: i64::from(left.subsec_nanos()),
        };
        let mut fds = [rustix::event::PollFd::new(&reader, rustix::event::PollFlags::IN)];
        if !rustix::event::poll(&mut fds, Some(&timeout)).is_ok_and(|ready| ready > 0) {
            continue;
        }
        match rustix::io::read(&reader, &mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                bytes.extend_from_slice(&buffer[..read]);
                if bytes.len() >= MAX_BYTES {
                    bytes.truncate(MAX_BYTES);
                    break;
                }
            }
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
    Some(clean(&String::from_utf8_lossy(&bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn prefers_utf8_text() {
        assert_eq!(
            choose_type(&types(&["text/html", "text/plain", "text/plain;charset=utf-8"])),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(choose_type(&types(&["STRING", "UTF8_STRING"])), Some("UTF8_STRING"));
        assert_eq!(choose_type(&types(&["image/png"])), None);
        assert_eq!(choose_type(&[]), None);
    }

    #[test]
    fn makes_one_line_of_text() {
        assert_eq!(clean("  fire\nfox\r\n"), "fire fox");
        assert_eq!(clean("a\tb\u{7}c"), "a bc");
        assert_eq!(clean("файлы"), "файлы");
    }
}
