use super::*;
use objc2::rc::Weak;
use std::cell::OnceCell;
use std::fmt::Write as _;
use std::num::NonZeroU16;
use vt100::{Color, Screen};

#[path = "window_terminal_input.rs"]
mod terminal_input;
use terminal_input::TerminalTextInput;

pub(super) struct TerminalKeys {
    controller: Weak<Controller>,
    enabled: Cell<bool>,
    application_cursor: Cell<bool>,
    text_input: OnceCell<TerminalTextInput>,
}

define_class!(
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TerminalKeys]
    pub(super) struct TerminalTranscript;

    impl TerminalTranscript {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let modifiers = event.modifierFlags();
            if !self.ivars().enabled.get() || modifiers.contains(NSEventModifierFlags::Command) {
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
                return;
            }
            let raw = event.characters().and_then(|chars| {
                terminal_keys(chars.to_string(), modifiers, self.ivars().application_cursor.get())
            });
            let input = self.ivars().text_input.get();
            let composing = input.is_some_and(TerminalTextInput::has_marked);
            if raw.as_deref() == Some("\x03") && modifiers.contains(NSEventModifierFlags::Control) {
                self.cancel_composition();
            } else if composing && raw.as_deref() == Some("\x1b") {
                self.cancel_composition();
                return;
            } else if (!modifiers.contains(NSEventModifierFlags::Control) || composing)
                && let Some(input) = input
            {
                if let Some(text) = input.handle(event, raw) {
                    self.send_text(text);
                }
                return;
            }
            if let Some(text) = raw {
                self.send_text(text);
            }
        }

        #[unsafe(method_id(inputContext))]
        fn text_input_context(&self) -> Option<Retained<NSTextInputContext>> {
            match self.ivars().text_input.get().filter(|_| self.ivars().enabled.get()) {
                Some(input) => Some(input.context()),
                None => unsafe { msg_send![super(self), inputContext] },
            }
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_terminal_input(&self) -> bool {
            self.cancel_composition();
            unsafe { msg_send![super(self), resignFirstResponder] }
        }
    }
);

impl TerminalTranscript {
    pub(super) fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        controller: &Controller,
    ) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(TerminalKeys {
            controller: Weak::new(controller),
            enabled: Cell::new(false),
            application_cursor: Cell::new(false),
            text_input: OnceCell::new(),
        });
        unsafe { msg_send![super(view), initWithFrame: frame] }
    }

    pub(super) fn attach_text_input(&self, line: &NSTextField, marked: &NSTextField) {
        assert!(
            self.ivars()
                .text_input
                .set(TerminalTextInput::new(self, line, marked))
                .is_ok()
        );
    }

    pub(super) fn set_direct_input(&self, enabled: bool) {
        self.ivars().enabled.set(enabled);
        if !enabled {
            self.cancel_composition();
        }
    }

    pub(super) fn cancel_composition(&self) {
        if let Some(input) = self.ivars().text_input.get() {
            input.cancel();
        }
    }

    fn direct_input_enabled(&self) -> bool {
        self.ivars().enabled.get()
    }

    fn send_text(&self, text: String) {
        if text.is_empty() || !self.direct_input_enabled() {
            return;
        }
        if text.len() > SHELL_WRITE_LIMIT
            || !self
                .ivars()
                .controller
                .load()
                .is_some_and(|controller| controller.send_terminal_keys(self, text))
        {
            NSBeep();
        }
    }
}

#[allow(non_upper_case_globals)] // Match AppKit's named key constants.
fn terminal_keys(
    characters: String,
    modifiers: NSEventModifierFlags,
    application_cursor: bool,
) -> Option<String> {
    let mut chars = characters.chars();
    let key = u32::from(chars.next()?);
    if chars.next().is_some() {
        return Some(characters);
    }
    let text = match key {
        3 if !modifiers.contains(NSEventModifierFlags::Control) => "\r", // Keypad Enter.
        NSBackTabCharacter if !modifiers.contains(NSEventModifierFlags::Control) => "\x1b[Z",
        NSUpArrowFunctionKey => {
            if application_cursor {
                "\x1bOA"
            } else {
                "\x1b[A"
            }
        }
        NSDownArrowFunctionKey => {
            if application_cursor {
                "\x1bOB"
            } else {
                "\x1b[B"
            }
        }
        NSLeftArrowFunctionKey => {
            if application_cursor {
                "\x1bOD"
            } else {
                "\x1b[D"
            }
        }
        NSRightArrowFunctionKey => {
            if application_cursor {
                "\x1bOC"
            } else {
                "\x1b[C"
            }
        }
        NSF1FunctionKey => "\x1bOP",
        NSF2FunctionKey => "\x1bOQ",
        NSF3FunctionKey => "\x1bOR",
        NSF4FunctionKey => "\x1bOS",
        NSF5FunctionKey => "\x1b[15~",
        NSF6FunctionKey => "\x1b[17~",
        NSF7FunctionKey => "\x1b[18~",
        NSF8FunctionKey => "\x1b[19~",
        NSF9FunctionKey => "\x1b[20~",
        NSF10FunctionKey => "\x1b[21~",
        NSF11FunctionKey => "\x1b[23~",
        NSF12FunctionKey => "\x1b[24~",
        NSDeleteFunctionKey => "\x1b[3~",
        NSHomeFunctionKey => {
            if application_cursor {
                "\x1bOH"
            } else {
                "\x1b[H"
            }
        }
        NSEndFunctionKey => {
            if application_cursor {
                "\x1bOF"
            } else {
                "\x1b[F"
            }
        }
        NSPageUpFunctionKey => "\x1b[5~",
        NSPageDownFunctionKey => "\x1b[6~",
        // AppKit identifies special keys using private-use characters.
        NSUpArrowFunctionKey..=0xf8ff => return None,
        _ => return Some(characters),
    };
    Some(text.into())
}

const TERMINAL_HISTORY_ROWS: usize = 320;
const TERMINAL_LINE_HEIGHT: f64 = 15.0;
const TERMINAL_CELL_WIDTH: f64 = 7.23;

pub(super) fn grid_size(view: &TerminalTranscript) -> (u16, u16) {
    let viewport = view
        .enclosingScrollView()
        .expect("terminal scroll view")
        .contentSize();
    let inset = view.textContainerInset();
    let rows =
        ((viewport.height - 2.0 * inset.height) / TERMINAL_LINE_HEIGHT).clamp(5., 120.) as u16;
    let cols = ((viewport.width - 2.0 * inset.width) / TERMINAL_CELL_WIDTH).clamp(16., 240.) as u16;
    (rows, cols)
}

#[derive(Default)]
struct TerminalReplies(String);

impl vt100::Callbacks for TerminalReplies {
    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        private: Option<u8>,
        intermediate: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if intermediate.is_some() || self.0.len() + 32 > SHELL_WRITE_LIMIT {
            return;
        }
        match (private, params, command) {
            (None, [[5]], 'n') => self.0.push_str("\x1b[0n"),
            (None | Some(b'?'), [[6]], 'n') => {
                let (row, col) = screen.cursor_position();
                let prefix = if private.is_some() { "?" } else { "" };
                let column = (col + 1).min(screen.size().1.get());
                let _ = write!(self.0, "\x1b[{prefix}{};{column}R", row + 1);
            }
            (None, [] | [[0]], 'c') => self.0.push_str("\x1b[?1;2c"),
            _ => {}
        }
    }
}

pub(super) struct TerminalScreen {
    parser: vt100::Parser<TerminalReplies>,
}

impl TerminalScreen {
    pub(super) fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new_with_callbacks(
                NonZeroU16::new(rows).expect("terminal rows"),
                NonZeroU16::new(cols).expect("terminal columns"),
                TERMINAL_HISTORY_ROWS,
                TerminalReplies::default(),
            ),
        }
    }

    pub(super) fn resize(&mut self, rows: u16, cols: u16, view: &TerminalTranscript) -> bool {
        let size = (
            NonZeroU16::new(rows).unwrap(),
            NonZeroU16::new(cols).unwrap(),
        );
        if self.parser.screen().size() == size {
            return false;
        }
        self.parser.set_size(size.0, size.1);
        self.refresh(view, true);
        true
    }

    pub(super) fn process(&mut self, bytes: &[u8], view: &TerminalTranscript) -> String {
        let alternate = self.parser.screen().alternate_screen();
        self.parser.process(bytes);
        view.ivars()
            .application_cursor
            .set(self.parser.screen().application_cursor());
        self.refresh(view, alternate != self.parser.screen().alternate_screen());
        std::mem::take(&mut self.parser.callbacks_mut().0)
    }

    pub(super) fn finish(&mut self, view: &TerminalTranscript, message: &str) {
        let primary = if self.parser.screen().alternate_screen() { "\x1b[?1049l" } else { "" };
        self.process(format!("{primary}\r\n\x1b[2K{message}\r\n").as_bytes(), view);
    }

    pub(super) fn refresh(&mut self, view: &TerminalTranscript, follow: bool) {
        let scroll = view.enclosingScrollView().expect("terminal scroll view");
        let clip = scroll.contentView();
        let bounds = clip.bounds();
        let at_end =
            view.frame().size.height - bounds.origin.y - bounds.size.height < TERMINAL_LINE_HEIGHT;
        let old_selection = NSTextInputClient::selectedRange(&**view);
        let frame = self.frame(view.ivars().enabled.get());
        let value = NSString::from_str(&frame.text);
        let text =
            NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &value);
        let entire = NSRange::new(0, text.length());
        let font = NSFont::monospacedSystemFontOfSize_weight(12., unsafe { NSFontWeightRegular });
        let bold = NSFont::monospacedSystemFontOfSize_weight(12., unsafe { NSFontWeightBold });
        let default_foreground = NSColor::textColor();
        let default_background = NSColor::textBackgroundColor();
        let paragraph = NSMutableParagraphStyle::new();
        paragraph.setLineBreakMode(NSLineBreakMode::ByClipping);
        paragraph.setMinimumLineHeight(TERMINAL_LINE_HEIGHT);
        paragraph.setMaximumLineHeight(TERMINAL_LINE_HEIGHT);
        if entire.length > 0 {
            unsafe {
                text.addAttribute_value_range(NSFontAttributeName, &font, entire);
                text.addAttribute_value_range(NSParagraphStyleAttributeName, &paragraph, entire);
                text.addAttribute_value_range(NSForegroundColorAttributeName, &default_foreground, entire);
            }
        }
        let underline = NSNumber::new_i32(1);
        for (range, style) in frame.styles {
            let foreground = terminal_color(style.foreground, default_foreground.clone());
            let background = terminal_color(style.background, default_background.clone());
            let (foreground, background) = if style.inverse {
                (background, foreground)
            } else {
                (foreground, background)
            };
            unsafe {
                text.addAttribute_value_range(NSForegroundColorAttributeName, &foreground, range);
                if style.inverse || style.background != Color::Default {
                    text.addAttribute_value_range(
                        NSBackgroundColorAttributeName,
                        &background,
                        range,
                    );
                }
                if style.bold {
                    text.addAttribute_value_range(NSFontAttributeName, &bold, range);
                }
                if style.underline {
                    text.addAttribute_value_range(NSUnderlineStyleAttributeName, &underline, range);
                }
            }
        }
        let storage = unsafe { view.textStorage().expect("terminal text storage") };
        storage.setAttributedString(&text);
        if old_selection.location.saturating_add(old_selection.length) <= entire.length {
            view.setSelectedRange(old_selection);
        }
        if at_end || follow {
            view.scrollRangeToVisible(NSRange::new(entire.length, 0));
        } else {
            clip.scrollToPoint(clip.constrainBoundsRect(bounds).origin);
            scroll.reflectScrolledClipView(&clip);
        }
    }

    fn frame(&mut self, show_cursor: bool) -> TerminalFrame {
        let screen = self.parser.screen_mut();
        let (rows, cols) = screen.size();
        let (rows, cols) = (rows.get(), cols.get());
        let mut frame = TerminalFrame::default();
        let mut remaining = screen.scrollback_len();
        while remaining > 0 {
            screen.set_scrollback(remaining);
            for row in 0..rows.min(remaining as u16) {
                frame.row(screen, row, cols, None);
            }
            remaining = remaining.saturating_sub(usize::from(rows));
        }
        screen.set_scrollback(0);
        let mut cursor = (show_cursor && !screen.hide_cursor()).then(|| screen.cursor_position());
        if let Some((row, col)) = &mut cursor {
            *col = (*col).min(cols - 1);
            if *col > 0
                && screen
                    .cell(*row, *col)
                    .is_some_and(vt100::Cell::is_wide_continuation)
            {
                *col -= 1;
            }
        }
        for row in 0..rows {
            frame.row(
                screen,
                row,
                cols,
                cursor.filter(|(r, _)| *r == row).map(|(_, c)| c),
            );
        }
        frame.text.pop();
        frame
    }
}

#[derive(Default)]
struct TerminalFrame {
    text: String,
    units: usize,
    styles: Vec<(NSRange, CellStyle)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CellStyle {
    foreground: Color,
    background: Color,
    inverse: bool,
    bold: bool,
    underline: bool,
}

impl TerminalFrame {
    fn row(&mut self, screen: &Screen, row: u16, cols: u16, cursor: Option<u16>) {
        let end = (0..cols).rev().find(|&col| {
            cursor == Some(col)
                || screen.cell(row, col).is_some_and(|cell| {
                    cell.has_contents()
                        || cell.bgcolor() != Color::Default
                        || cell.inverse()
                        || cell.underline()
                })
        });
        if let Some(end) = end {
            for col in 0..=end {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let value = if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                };
                let style = CellStyle {
                    foreground: cell.fgcolor(),
                    background: cell.bgcolor(),
                    inverse: cell.inverse() ^ (cursor == Some(col)),
                    bold: cell.bold(),
                    underline: cell.underline(),
                };
                let length = value.encode_utf16().count();
                if style.foreground != Color::Default
                    || style.background != Color::Default
                    || style.inverse
                    || style.bold
                    || style.underline
                {
                    if let Some((range, prior)) = self.styles.last_mut()
                        && *prior == style
                        && range.location + range.length == self.units
                    {
                        range.length += length;
                    } else {
                        self.styles.push((NSRange::new(self.units, length), style));
                    }
                }
                self.text.push_str(value);
                self.units += length;
            }
        }
        self.text.push('\n');
        self.units += 1;
    }
}

fn terminal_color(color: Color, default: Retained<NSColor>) -> Retained<NSColor> {
    const BASIC: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 49, 49),
        (36, 128, 65),
        (156, 120, 17),
        (36, 114, 200),
        (151, 49, 157),
        (17, 128, 144),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (229, 229, 16),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (255, 255, 255),
    ];
    let (red, green, blue) = match color {
        Color::Default => return default,
        Color::Rgb(red, green, blue) => (red, green, blue),
        Color::Idx(index @ 0..=15) => BASIC[usize::from(index)],
        Color::Idx(index @ 16..=231) => {
            const RAMP: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let offset = usize::from(index - 16);
            (RAMP[offset / 36], RAMP[offset / 6 % 6], RAMP[offset % 6])
        }
        Color::Idx(index) => {
            let gray = 8 + 10 * (index - 232);
            (gray, gray, gray)
        }
    };
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(red) / 255.,
        f64::from(green) / 255.,
        f64::from(blue) / 255.,
        1.,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_redraws_split_sequences_and_restores_the_normal_screen() {
        let mut terminal = TerminalScreen::new(5, 40);
        terminal.parser.process(b"Old progress\r\x1b[");
        terminal.parser.process(b"2KWorking \xe9\x9b");
        terminal.parser.process(b"\xaa\r\n");
        assert_eq!(terminal.frame(false).text.trim_end(), "Working 雪");
        terminal
            .parser
            .process(b"\x1b[?1049h\x1b[3;5H\x1b[32mAlternate\x1b[0m\x1b[6n");
        let alternate = terminal.frame(true);
        assert!(!alternate.text.contains("Working"));
        assert!(
            alternate
                .text
                .lines()
                .nth(2)
                .unwrap()
                .starts_with("    Alternate")
        );
        assert!(
            alternate
                .styles
                .iter()
                .any(|(_, style)| style.foreground == Color::Idx(2))
        );
        assert!(alternate.styles.iter().any(|(_, style)| style.inverse));
        assert_eq!(terminal.parser.callbacks().0, "\x1b[3;14R");
        terminal.parser.process(b"\x1b[?1049l");
        assert_eq!(terminal.frame(false).text.trim_end(), "Working 雪");
    }

    #[test]
    fn terminal_keeps_bounded_scrollback_without_leaking_alternate_content() {
        let mut terminal = TerminalScreen::new(5, 40);
        for line in 0..400 {
            terminal
                .parser
                .process(format!("line-{line:03}\r\n").as_bytes());
        }
        let normal = terminal.frame(false).text;
        assert_eq!(normal.split('\n').count(), TERMINAL_HISTORY_ROWS + 5);
        assert!(!normal.contains("line-001"));
        assert!(normal.contains("line-399"));
        terminal.parser.process(b"\x1b[?1049hfull-screen");
        assert!(!terminal.frame(false).text.contains("line-399"));
        terminal.parser.process(b"\x1b[?1049l");
        assert_eq!(terminal.frame(false).text, normal);
    }

    #[test]
    fn direct_input_uses_the_active_application_cursor_mode() {
        let flags = NSEventModifierFlags::empty();
        let press_up = (char::from_u32(NSUpArrowFunctionKey).unwrap()).to_string();
        assert_eq!(
            terminal_keys(press_up.clone(), flags, false).as_deref(),
            Some("\x1b[A")
        );
        assert_eq!(
            terminal_keys(press_up, flags, true).as_deref(),
            Some("\x1bOA")
        );
    }
}
