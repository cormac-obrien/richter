use bevy_ecs::component::Component;

/// Accumulates command text that may arrive in fragments, yielding only complete lines.
///
/// Equivalent to appending to Quake's command buffer with `Cbuf_AddText`: QuakeC often builds a
/// single command from several `stuffcmd`/`localcmd` calls (e.g. `"fog "`, `ftos(density)`, `" "`,
/// …, `"\n"`), as it can't concatenate strings. Parsing each fragment on its own would run `fog`
/// with no arguments, then a command named after each number.
#[derive(Component, Default, Debug, Clone, PartialEq, Eq)]
pub struct CmdTextBuffer(String);

impl CmdTextBuffer {
    /// Appends `text`, returning every complete line buffered so far (up to and including the last
    /// `\n`), or `None` if there is no complete line yet. Any trailing partial line stays buffered.
    pub fn push(&mut self, text: &str) -> Option<String> {
        self.0.push_str(text);
        let end = self.0.rfind('\n')? + 1;
        let rest = self.0.split_off(end);
        Some(std::mem::replace(&mut self.0, rest))
    }

    /// The buffered partial line.
    pub fn pending(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn no_newline_buffers() {
        let mut buf = CmdTextBuffer::default();
        assert_eq!(buf.push("fog "), None);
        assert_eq!(buf.pending(), "fog ");
    }

    #[test]
    fn joins_fragments() {
        let mut buf = CmdTextBuffer::default();
        for frag in ["v_cshift ", "0", " ", "0.5", " ", "2", " ", "64"] {
            assert_eq!(buf.push(frag), None);
        }
        assert_eq!(buf.push("\n").as_deref(), Some("v_cshift 0 0.5 2 64\n"));
        assert_eq!(buf.pending(), "");
    }

    #[test]
    fn multiple_lines() {
        let mut buf = CmdTextBuffer::default();
        assert_eq!(buf.push("a 1\nb 2\n").as_deref(), Some("a 1\nb 2\n"));
        assert_eq!(buf.pending(), "");
    }

    #[test]
    fn keeps_trailing_partial() {
        let mut buf = CmdTextBuffer::default();
        assert_eq!(buf.push("a 1\nb ").as_deref(), Some("a 1\n"));
        assert_eq!(buf.pending(), "b ");
        assert_eq!(buf.push("2\n").as_deref(), Some("b 2\n"));
        assert_eq!(buf.pending(), "");
    }
}
