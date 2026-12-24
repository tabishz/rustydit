//! Guards against chord characters leaking into a picker that was
//! just opened by that chord (Phase 5).
//!
//! Opening the Command Palette / Goto Anything with e.g.
//! `Cmd+Shift+P` can be followed by character events belonging to
//! the still-held keys of that same chord — key repeats of `P`, or
//! synthetic events whose modifier state no longer matches — which
//! the freshly opened picker would otherwise insert into its
//! filter text (observed as stray letters right after opening).
//!
//! The guard is armed with the physical key code of the opening
//! press. While armed, plain character presses are suppressed. The
//! guard clears when that physical key is released, so genuine
//! typing after releasing the chord is accepted normally.

use winit::keyboard::{KeyCode, PhysicalKey};

/// Tracks the physical key that opened a picker via a chord,
/// until that key is released.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ChordGuard {
    armed: Option<KeyCode>,
}

impl ChordGuard {
    /// A disarmed guard (nothing suppressed).
    pub fn new() -> Self {
        Self { armed: None }
    }

    /// Arms the guard with the opening press's physical key code.
    pub fn arm(&mut self, code: KeyCode) {
        self.armed = Some(code);
    }

    /// Disarms unconditionally (e.g. the picker closed before the
    /// opening key's release was seen).
    pub fn clear(&mut self) {
        self.armed = None;
    }

    /// Whether the guard is currently armed.
    pub fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// A physical key was released; clears the guard when it was
    /// the opening key.
    pub fn on_release(&mut self, physical: &PhysicalKey) {
        if let PhysicalKey::Code(code) = physical {
            if self.armed == Some(*code) {
                self.armed = None;
            }
        }
    }

    /// Whether a key press should be suppressed as belonging to
    /// the opening chord. Any press while the opening key is still
    /// held counts: it is either a repeat of the opening key or a
    /// press entangled with the chord's still-held modifiers.
    /// Callers apply this to plain character presses only (no
    /// Cmd/Alt/Ctrl), so named keys and clipboard chords keep
    /// working.
    pub fn suppresses_press(&self, _physical: &PhysicalKey) -> bool {
        self.armed.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(c: KeyCode) -> PhysicalKey {
        PhysicalKey::Code(c)
    }

    #[test]
    fn chord_open_then_held_key_chars_ignored_until_release() {
        let mut guard = ChordGuard::new();
        // Cmd+Shift+P opens the palette: arm with the P key.
        guard.arm(KeyCode::KeyP);
        assert!(guard.is_armed());
        // Key-repeat of P (and any other press entangled with the
        // still-held chord) is suppressed.
        assert!(guard.suppresses_press(&code(KeyCode::KeyP)));
        assert!(guard.suppresses_press(&code(KeyCode::KeyD)));
        // Releasing some other key does not clear the guard.
        guard.on_release(&code(KeyCode::KeyD));
        assert!(guard.is_armed());
        assert!(guard.suppresses_press(&code(KeyCode::KeyP)));
        // Releasing the opening key clears it; genuine later
        // typing (including the same letter) is accepted.
        guard.on_release(&code(KeyCode::KeyP));
        assert!(!guard.is_armed());
        assert!(!guard.suppresses_press(&code(KeyCode::KeyP)));
        assert!(!guard.suppresses_press(&code(KeyCode::KeyD)));
    }

    #[test]
    fn clear_disarms() {
        let mut guard = ChordGuard::new();
        guard.arm(KeyCode::KeyP);
        guard.clear();
        assert!(!guard.is_armed());
        assert!(!guard.suppresses_press(&code(KeyCode::KeyP)));
    }

    #[test]
    fn unmapped_release_does_not_clear() {
        let mut guard = ChordGuard::new();
        guard.arm(KeyCode::KeyP);
        guard.on_release(&PhysicalKey::Unidentified(
            winit::keyboard::NativeKeyCode::MacOS(0),
        ));
        assert!(guard.is_armed());
    }
}
