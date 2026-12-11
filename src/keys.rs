// Ported from Playwright 1.64.1 (https://github.com/microsoft/playwright):
//   packages/playwright-core/src/server/usKeyboardLayout.ts (the US layout table)
//   packages/playwright-core/src/server/macEditingCommands.ts (the macOS command table)
//   packages/playwright-core/src/server/input.ts (`Keyboard`: key lookup, `press` splitting,
//     `type`, `buildLayoutClosure`, `resolveSmartModifierString`)
//   packages/playwright-core/src/server/chromium/crInput.ts (`RawKeyboardImpl._commandsForCode`)
//
// Copyright (c) Microsoft Corporation.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Keyboard input as Playwright sends it to Chrome with `Input.dispatchKeyEvent`.
//!
//! Pages react to the exact `key`, `code`, `text` and key code of an event, so prowl
//! reproduces Playwright's US layout and rules instead of inventing its own.
//!
//! A press of `"Control+Shift+A"` mirrors `Keyboard.press` and crInput.js:
//!
//! ```text
//! held = 0
//! for name in split(combo)?:                        // down, in order
//!     d = describe(name, held)?                     // held does NOT include this key yet
//!     if let Some(bit) = modifier(&d.key) { held |= bit }
//!     Input.dispatchKeyEvent {
//!         type: if d.text.is_empty() { "rawKeyDown" } else { "keyDown" },
//!         modifiers: held,                          // now including this key
//!         windowsVirtualKeyCode: d.key_code, code: d.code, key: d.key,
//!         text: d.text, unmodifiedText: d.text,
//!         commands: commands(held, d.code),
//!         autoRepeat: false, location: d.location, isKeypad: d.location == 3,
//!     }
//! for name in split(combo)?.rev():                  // up, in reverse
//!     d = describe(name, held)?                     // held still includes this key
//!     if let Some(bit) = modifier(&d.key) { held &= !bit }
//!     Input.dispatchKeyEvent {
//!         type: "keyUp", modifiers: held,           // now without this key
//!         key: d.key, windowsVirtualKeyCode: d.key_code, code: d.code,
//!         location: d.location, isKeypad: d.location == 3,
//!     }
//! ```
//!
//! `autoRepeat` is true in Playwright only when a key is pressed again while already
//! down, which a single press never does. Typing text sends each character with
//! [`typable`] as a press and every other one with `Input.insertText`.

/// Modifier bits as CDP's `modifiers` field: Alt 1, Control 2, Meta 4, Shift 8.
pub const ALT: u32 = 1;
pub const CONTROL: u32 = 2;
pub const META: u32 = 4;
pub const SHIFT: u32 = 8;

/// What Playwright sends for one key with `modifiers` held.
///
/// `key_code` is Playwright's `keyCodeWithoutLocation`, the value crInput.js sends as
/// `windowsVirtualKeyCode` (16 rather than 160 for ShiftLeft).
#[derive(Debug, Clone, PartialEq)]
pub struct KeyDescription {
    pub key: String,
    pub code: &'static str,
    pub key_code: u32,
    pub text: String,
    pub location: u32,
}

/// Playwright's `keypadLocation`: crInput.js sets `isKeypad` for it.
pub const KEYPAD_LOCATION: u32 = 3;

/// One entry of Playwright's `USKeyboardLayout`; zero and "" mean the field is absent.
struct Key {
    code: &'static str,
    key_code: u32,
    key_code_without_location: u32,
    shift_key_code: u32,
    key: &'static str,
    shift_key: &'static str,
    text: &'static str,
    location: u32,
}

const K: Key = Key {
    code: "",
    key_code: 0,
    key_code_without_location: 0,
    shift_key_code: 0,
    key: "",
    shift_key: "",
    text: "",
    location: 0,
};

/// A key with neither shifted form nor location.
const fn k(code: &'static str, key_code: u32, key: &'static str) -> Key {
    Key {
        code,
        key_code,
        key,
        ..K
    }
}

/// A key whose shifted form is another character.
const fn s(code: &'static str, key_code: u32, key: &'static str, shift_key: &'static str) -> Key {
    Key {
        code,
        key_code,
        key,
        shift_key,
        ..K
    }
}

/// A left or right modifier key, sent with the key code that has no location.
const fn m(
    code: &'static str,
    key_code: u32,
    without: u32,
    key: &'static str,
    location: u32,
) -> Key {
    Key {
        code,
        key_code,
        key_code_without_location: without,
        key,
        location,
        ..K
    }
}

/// A numpad key that types a digit only with Shift held.
const fn n(
    code: &'static str,
    key_code: u32,
    shift_key_code: u32,
    key: &'static str,
    shift_key: &'static str,
) -> Key {
    Key {
        code,
        key_code,
        shift_key_code,
        key,
        shift_key,
        location: KEYPAD_LOCATION,
        ..K
    }
}

/// A numpad key without a shifted form.
const fn p(code: &'static str, key_code: u32, key: &'static str) -> Key {
    Key {
        code,
        key_code,
        key,
        location: KEYPAD_LOCATION,
        ..K
    }
}

/// Playwright's `USKeyboardLayout`, in its order.
static LAYOUT: [Key; 111] = [
    // Functions row
    k("Escape", 27, "Escape"),
    k("F1", 112, "F1"),
    k("F2", 113, "F2"),
    k("F3", 114, "F3"),
    k("F4", 115, "F4"),
    k("F5", 116, "F5"),
    k("F6", 117, "F6"),
    k("F7", 118, "F7"),
    k("F8", 119, "F8"),
    k("F9", 120, "F9"),
    k("F10", 121, "F10"),
    k("F11", 122, "F11"),
    k("F12", 123, "F12"),
    // Numbers row
    s("Backquote", 192, "`", "~"),
    s("Digit1", 49, "1", "!"),
    s("Digit2", 50, "2", "@"),
    s("Digit3", 51, "3", "#"),
    s("Digit4", 52, "4", "$"),
    s("Digit5", 53, "5", "%"),
    s("Digit6", 54, "6", "^"),
    s("Digit7", 55, "7", "&"),
    s("Digit8", 56, "8", "*"),
    s("Digit9", 57, "9", "("),
    s("Digit0", 48, "0", ")"),
    s("Minus", 189, "-", "_"),
    s("Equal", 187, "=", "+"),
    s("Backslash", 220, "\\", "|"),
    k("Backspace", 8, "Backspace"),
    // First row
    k("Tab", 9, "Tab"),
    s("KeyQ", 81, "q", "Q"),
    s("KeyW", 87, "w", "W"),
    s("KeyE", 69, "e", "E"),
    s("KeyR", 82, "r", "R"),
    s("KeyT", 84, "t", "T"),
    s("KeyY", 89, "y", "Y"),
    s("KeyU", 85, "u", "U"),
    s("KeyI", 73, "i", "I"),
    s("KeyO", 79, "o", "O"),
    s("KeyP", 80, "p", "P"),
    s("BracketLeft", 219, "[", "{"),
    s("BracketRight", 221, "]", "}"),
    // Second row
    k("CapsLock", 20, "CapsLock"),
    s("KeyA", 65, "a", "A"),
    s("KeyS", 83, "s", "S"),
    s("KeyD", 68, "d", "D"),
    s("KeyF", 70, "f", "F"),
    s("KeyG", 71, "g", "G"),
    s("KeyH", 72, "h", "H"),
    s("KeyJ", 74, "j", "J"),
    s("KeyK", 75, "k", "K"),
    s("KeyL", 76, "l", "L"),
    s("Semicolon", 186, ";", ":"),
    s("Quote", 222, "'", "\""),
    Key {
        text: "\r",
        ..k("Enter", 13, "Enter")
    },
    // Third row
    m("ShiftLeft", 160, 16, "Shift", 1),
    s("KeyZ", 90, "z", "Z"),
    s("KeyX", 88, "x", "X"),
    s("KeyC", 67, "c", "C"),
    s("KeyV", 86, "v", "V"),
    s("KeyB", 66, "b", "B"),
    s("KeyN", 78, "n", "N"),
    s("KeyM", 77, "m", "M"),
    s("Comma", 188, ",", "<"),
    s("Period", 190, ".", ">"),
    s("Slash", 191, "/", "?"),
    m("ShiftRight", 161, 16, "Shift", 2),
    // Last row
    m("ControlLeft", 162, 17, "Control", 1),
    m("MetaLeft", 91, 0, "Meta", 1),
    m("AltLeft", 164, 18, "Alt", 1),
    k("Space", 32, " "),
    m("AltRight", 165, 18, "Alt", 2),
    k("AltGraph", 225, "AltGraph"),
    m("MetaRight", 92, 0, "Meta", 2),
    k("ContextMenu", 93, "ContextMenu"),
    m("ControlRight", 163, 17, "Control", 2),
    // Center block
    k("PrintScreen", 44, "PrintScreen"),
    k("ScrollLock", 145, "ScrollLock"),
    k("Pause", 19, "Pause"),
    k("PageUp", 33, "PageUp"),
    k("PageDown", 34, "PageDown"),
    k("Insert", 45, "Insert"),
    k("Delete", 46, "Delete"),
    k("Home", 36, "Home"),
    k("End", 35, "End"),
    k("ArrowLeft", 37, "ArrowLeft"),
    k("ArrowUp", 38, "ArrowUp"),
    k("ArrowRight", 39, "ArrowRight"),
    k("ArrowDown", 40, "ArrowDown"),
    // Media keys
    k("AudioVolumeMute", 173, "AudioVolumeMute"),
    k("AudioVolumeDown", 174, "AudioVolumeDown"),
    k("AudioVolumeUp", 175, "AudioVolumeUp"),
    k("MediaTrackNext", 176, "MediaTrackNext"),
    k("MediaTrackPrevious", 177, "MediaTrackPrevious"),
    k("MediaPlayPause", 179, "MediaPlayPause"),
    // Numpad
    k("NumLock", 144, "NumLock"),
    p("NumpadDivide", 111, "/"),
    p("NumpadMultiply", 106, "*"),
    p("NumpadSubtract", 109, "-"),
    n("Numpad7", 36, 103, "Home", "7"),
    n("Numpad8", 38, 104, "ArrowUp", "8"),
    n("Numpad9", 33, 105, "PageUp", "9"),
    n("Numpad4", 37, 100, "ArrowLeft", "4"),
    n("Numpad5", 12, 101, "Clear", "5"),
    n("Numpad6", 39, 102, "ArrowRight", "6"),
    p("NumpadAdd", 107, "+"),
    n("Numpad1", 35, 97, "End", "1"),
    n("Numpad2", 40, 98, "ArrowDown", "2"),
    n("Numpad3", 34, 99, "PageDown", "3"),
    n("Numpad0", 45, 96, "Insert", "0"),
    n("NumpadDecimal", 46, 110, "Delete", "."),
    Key {
        text: "\r",
        ..p("NumpadEnter", 13, "Enter")
    },
];

/// Playwright's `aliases`: extra names for a code, which never get a shifted form.
static ALIASES: [(&str, &str); 6] = [
    ("Shift", "ShiftLeft"),
    ("Control", "ControlLeft"),
    ("Alt", "AltLeft"),
    ("Meta", "MetaLeft"),
    ("\n", "Enter"),
    ("\r", "Enter"),
];

/// How a name was found in Playwright's layout map (`buildLayoutClosure`).
enum Found {
    /// By code: the only entries that switch to their shifted form with Shift held.
    Code(&'static Key),
    /// By alias or by the character a key types without Shift.
    Plain(&'static Key),
    /// By the character a key types with Shift.
    Shifted(&'static Key),
}

fn by_code(code: &str) -> Option<&'static Key> {
    LAYOUT.iter().find(|k| k.code == code)
}

/// Looks a name up as Playwright's map does. Names never collide across the kinds
/// (codes are words, characters one long, aliases distinct), so the order of the
/// checks does not matter.
fn lookup(name: &str) -> Option<Found> {
    if let Some(key) = by_code(name) {
        return Some(Found::Code(key));
    }
    if let Some((_, code)) = ALIASES.iter().find(|(alias, _)| *alias == name) {
        return by_code(code).map(Found::Plain);
    }
    // Keys with a location (left/right, numpad) are reachable only by code.
    let mut unlocated = LAYOUT.iter().filter(|k| k.location == 0);
    unlocated.find_map(|k| {
        if k.key.len() == 1 && k.key == name {
            Some(Found::Plain(k))
        } else if !k.shift_key.is_empty() && k.shift_key == name {
            Some(Found::Shifted(k))
        } else {
            None
        }
    })
}

/// Playwright's `resolveSmartModifierString`: "ControlOrMeta" is Meta on macOS.
fn resolve(name: &str, mac: bool) -> &str {
    match name {
        "ControlOrMeta" if mac => "Meta",
        "ControlOrMeta" => "Control",
        _ => name,
    }
}

fn unshifted(key: &'static Key) -> KeyDescription {
    KeyDescription {
        key: key.key.to_owned(),
        code: key.code,
        key_code: if key.key_code_without_location != 0 {
            key.key_code_without_location
        } else {
            key.key_code
        },
        // A one-character key types itself; only Enter has an explicit text.
        text: if key.key.len() == 1 {
            key.key
        } else {
            key.text
        }
        .to_owned(),
        location: key.location,
    }
}

fn shifted(key: &'static Key) -> KeyDescription {
    let mut description = unshifted(key);
    description.key = key.shift_key.to_owned();
    description.text = key.shift_key.to_owned();
    if key.shift_key_code != 0 {
        description.key_code = key.shift_key_code;
    }
    description
}

/// Playwright's `_keyDescriptionForString(name)` with the given modifiers held (shift picks the shifted key and text; Playwright's rules for when text is cleared). Err("Unknown key: \"<name>\"") like Playwright.
///
/// Only names that are codes ("KeyA", "Digit1") switch with Shift: in Playwright
/// `Shift+a` sends key "a" and text "a", while `Shift+KeyA` sends "A".
pub fn describe(name: &str, modifiers: u32) -> Result<KeyDescription, String> {
    describe_on(name, modifiers, cfg!(target_os = "macos"))
}

fn describe_on(name: &str, modifiers: u32, mac: bool) -> Result<KeyDescription, String> {
    let name = resolve(name, mac);
    let shift = modifiers & SHIFT != 0;
    let mut description = match lookup(name).ok_or_else(|| format!("Unknown key: \"{name}\""))? {
        Found::Code(key) if shift && !key.shift_key.is_empty() => shifted(key),
        Found::Code(key) | Found::Plain(key) => unshifted(key),
        Found::Shifted(key) => shifted(key),
    };
    // Any modifier other than Shift alone turns the key into a shortcut that types nothing.
    if modifiers & !SHIFT != 0 {
        description.text.clear();
    }
    Ok(description)
}

/// Playwright's `press` splitting of "Control+Shift+A", "Control++", "+" into key names, with its errors.
///
/// A "+" splits only after a non-empty name, so "+" and "Control++" keep the plus key.
/// Playwright's splitting itself never fails; it fails when pressing an unknown name
/// ("Shift+" leaves an empty last name: `Unknown key: ""`). This checks every name up
/// front with that same error, so nothing is sent for a bad combination, where
/// Playwright would already have pressed the names before the bad one.
pub fn split(combo: &str) -> Result<Vec<String>, String> {
    let mut keys = Vec::new();
    let mut building = String::new();
    for c in combo.chars() {
        if c == '+' && !building.is_empty() {
            keys.push(std::mem::take(&mut building));
        } else {
            building.push(c);
        }
    }
    keys.push(building);
    for key in &keys {
        describe(key, 0)?;
    }
    Ok(keys)
}

/// The bit of a modifier key name ("Alt", "Control", "Meta", "Shift"; also "ControlOrMeta" resolved for the current OS as Playwright does), None otherwise.
///
/// As in Playwright, a key counts as a modifier by the key it sends, so "ShiftLeft"
/// and "ControlRight" are modifiers too.
pub fn modifier(name: &str) -> Option<u32> {
    modifier_on(name, cfg!(target_os = "macos"))
}

fn modifier_on(name: &str, mac: bool) -> Option<u32> {
    let key = match lookup(resolve(name, mac))? {
        Found::Code(key) | Found::Plain(key) => key.key,
        Found::Shifted(key) => key.shift_key,
    };
    match key {
        "Alt" => Some(ALT),
        "Control" => Some(CONTROL),
        "Meta" => Some(META),
        "Shift" => Some(SHIFT),
        _ => None,
    }
}

/// Playwright's `macEditingCommands`: the Cocoa selectors Chrome runs for a shortcut
/// on macOS, where it does not derive them from the key event itself.
static MAC_COMMANDS: [(&str, &[&str]); 114] = [
    ("Backspace", &["deleteBackward:"]),
    ("Enter", &["insertNewline:"]),
    ("NumpadEnter", &["insertNewline:"]),
    ("Escape", &["cancelOperation:"]),
    ("ArrowUp", &["moveUp:"]),
    ("ArrowDown", &["moveDown:"]),
    ("ArrowLeft", &["moveLeft:"]),
    ("ArrowRight", &["moveRight:"]),
    ("F5", &["complete:"]),
    ("Delete", &["deleteForward:"]),
    ("Home", &["scrollToBeginningOfDocument:"]),
    ("End", &["scrollToEndOfDocument:"]),
    ("PageUp", &["scrollPageUp:"]),
    ("PageDown", &["scrollPageDown:"]),
    ("Shift+Backspace", &["deleteBackward:"]),
    ("Shift+Enter", &["insertNewline:"]),
    ("Shift+NumpadEnter", &["insertNewline:"]),
    ("Shift+Escape", &["cancelOperation:"]),
    ("Shift+ArrowUp", &["moveUpAndModifySelection:"]),
    ("Shift+ArrowDown", &["moveDownAndModifySelection:"]),
    ("Shift+ArrowLeft", &["moveLeftAndModifySelection:"]),
    ("Shift+ArrowRight", &["moveRightAndModifySelection:"]),
    ("Shift+F5", &["complete:"]),
    ("Shift+Delete", &["deleteForward:"]),
    (
        "Shift+Home",
        &["moveToBeginningOfDocumentAndModifySelection:"],
    ),
    ("Shift+End", &["moveToEndOfDocumentAndModifySelection:"]),
    ("Shift+PageUp", &["pageUpAndModifySelection:"]),
    ("Shift+PageDown", &["pageDownAndModifySelection:"]),
    ("Shift+Numpad5", &["delete:"]),
    ("Control+Tab", &["selectNextKeyView:"]),
    ("Control+Enter", &["insertLineBreak:"]),
    ("Control+NumpadEnter", &["insertLineBreak:"]),
    ("Control+Quote", &["insertSingleQuoteIgnoringSubstitution:"]),
    ("Control+KeyA", &["moveToBeginningOfParagraph:"]),
    ("Control+KeyB", &["moveBackward:"]),
    ("Control+KeyD", &["deleteForward:"]),
    ("Control+KeyE", &["moveToEndOfParagraph:"]),
    ("Control+KeyF", &["moveForward:"]),
    ("Control+KeyH", &["deleteBackward:"]),
    ("Control+KeyK", &["deleteToEndOfParagraph:"]),
    ("Control+KeyL", &["centerSelectionInVisibleArea:"]),
    ("Control+KeyN", &["moveDown:"]),
    (
        "Control+KeyO",
        &["insertNewlineIgnoringFieldEditor:", "moveBackward:"],
    ),
    ("Control+KeyP", &["moveUp:"]),
    ("Control+KeyT", &["transpose:"]),
    ("Control+KeyV", &["pageDown:"]),
    ("Control+KeyY", &["yank:"]),
    (
        "Control+Backspace",
        &["deleteBackwardByDecomposingPreviousCharacter:"],
    ),
    ("Control+ArrowUp", &["scrollPageUp:"]),
    ("Control+ArrowDown", &["scrollPageDown:"]),
    ("Control+ArrowLeft", &["moveToLeftEndOfLine:"]),
    ("Control+ArrowRight", &["moveToRightEndOfLine:"]),
    ("Shift+Control+Enter", &["insertLineBreak:"]),
    ("Shift+Control+NumpadEnter", &["insertLineBreak:"]),
    ("Shift+Control+Tab", &["selectPreviousKeyView:"]),
    (
        "Shift+Control+Quote",
        &["insertDoubleQuoteIgnoringSubstitution:"],
    ),
    (
        "Shift+Control+KeyA",
        &["moveToBeginningOfParagraphAndModifySelection:"],
    ),
    ("Shift+Control+KeyB", &["moveBackwardAndModifySelection:"]),
    (
        "Shift+Control+KeyE",
        &["moveToEndOfParagraphAndModifySelection:"],
    ),
    ("Shift+Control+KeyF", &["moveForwardAndModifySelection:"]),
    ("Shift+Control+KeyN", &["moveDownAndModifySelection:"]),
    ("Shift+Control+KeyP", &["moveUpAndModifySelection:"]),
    ("Shift+Control+KeyV", &["pageDownAndModifySelection:"]),
    (
        "Shift+Control+Backspace",
        &["deleteBackwardByDecomposingPreviousCharacter:"],
    ),
    ("Shift+Control+ArrowUp", &["scrollPageUp:"]),
    ("Shift+Control+ArrowDown", &["scrollPageDown:"]),
    (
        "Shift+Control+ArrowLeft",
        &["moveToLeftEndOfLineAndModifySelection:"],
    ),
    (
        "Shift+Control+ArrowRight",
        &["moveToRightEndOfLineAndModifySelection:"],
    ),
    ("Alt+Backspace", &["deleteWordBackward:"]),
    ("Alt+Enter", &["insertNewlineIgnoringFieldEditor:"]),
    ("Alt+NumpadEnter", &["insertNewlineIgnoringFieldEditor:"]),
    ("Alt+Escape", &["complete:"]),
    (
        "Alt+ArrowUp",
        &["moveBackward:", "moveToBeginningOfParagraph:"],
    ),
    ("Alt+ArrowDown", &["moveForward:", "moveToEndOfParagraph:"]),
    ("Alt+ArrowLeft", &["moveWordLeft:"]),
    ("Alt+ArrowRight", &["moveWordRight:"]),
    ("Alt+Delete", &["deleteWordForward:"]),
    ("Alt+PageUp", &["pageUp:"]),
    ("Alt+PageDown", &["pageDown:"]),
    ("Shift+Alt+Backspace", &["deleteWordBackward:"]),
    ("Shift+Alt+Enter", &["insertNewlineIgnoringFieldEditor:"]),
    (
        "Shift+Alt+NumpadEnter",
        &["insertNewlineIgnoringFieldEditor:"],
    ),
    ("Shift+Alt+Escape", &["complete:"]),
    (
        "Shift+Alt+ArrowUp",
        &["moveParagraphBackwardAndModifySelection:"],
    ),
    (
        "Shift+Alt+ArrowDown",
        &["moveParagraphForwardAndModifySelection:"],
    ),
    ("Shift+Alt+ArrowLeft", &["moveWordLeftAndModifySelection:"]),
    (
        "Shift+Alt+ArrowRight",
        &["moveWordRightAndModifySelection:"],
    ),
    ("Shift+Alt+Delete", &["deleteWordForward:"]),
    ("Shift+Alt+PageUp", &["pageUp:"]),
    ("Shift+Alt+PageDown", &["pageDown:"]),
    ("Control+Alt+KeyB", &["moveWordBackward:"]),
    ("Control+Alt+KeyF", &["moveWordForward:"]),
    ("Control+Alt+Backspace", &["deleteWordBackward:"]),
    (
        "Shift+Control+Alt+KeyB",
        &["moveWordBackwardAndModifySelection:"],
    ),
    (
        "Shift+Control+Alt+KeyF",
        &["moveWordForwardAndModifySelection:"],
    ),
    ("Shift+Control+Alt+Backspace", &["deleteWordBackward:"]),
    ("Meta+NumpadSubtract", &["cancel:"]),
    ("Meta+Backspace", &["deleteToBeginningOfLine:"]),
    ("Meta+ArrowUp", &["moveToBeginningOfDocument:"]),
    ("Meta+ArrowDown", &["moveToEndOfDocument:"]),
    ("Meta+ArrowLeft", &["moveToLeftEndOfLine:"]),
    ("Meta+ArrowRight", &["moveToRightEndOfLine:"]),
    ("Shift+Meta+NumpadSubtract", &["cancel:"]),
    ("Shift+Meta+Backspace", &["deleteToBeginningOfLine:"]),
    (
        "Shift+Meta+ArrowUp",
        &["moveToBeginningOfDocumentAndModifySelection:"],
    ),
    (
        "Shift+Meta+ArrowDown",
        &["moveToEndOfDocumentAndModifySelection:"],
    ),
    (
        "Shift+Meta+ArrowLeft",
        &["moveToLeftEndOfLineAndModifySelection:"],
    ),
    (
        "Shift+Meta+ArrowRight",
        &["moveToRightEndOfLineAndModifySelection:"],
    ),
    ("Meta+KeyA", &["selectAll:"]),
    ("Meta+KeyC", &["copy:"]),
    ("Meta+KeyX", &["cut:"]),
    ("Meta+KeyV", &["paste:"]),
    ("Meta+KeyZ", &["undo:"]),
    ("Shift+Meta+KeyZ", &["redo:"]),
];

/// On macOS, the editing commands Chrome needs for a shortcut (Playwright's macEditingCommands lookup, built from modifiers and code as Playwright builds it); empty elsewhere.
///
/// `modifiers` are those held including the key itself, as on keyDown.
pub fn commands(modifiers: u32, code: &str) -> Vec<&'static str> {
    commands_on(modifiers, code, cfg!(target_os = "macos"))
}

fn commands_on(modifiers: u32, code: &str, mac: bool) -> Vec<&'static str> {
    if !mac {
        return Vec::new();
    }
    let mut shortcut = String::new();
    for (bit, name) in [
        (SHIFT, "Shift+"),
        (CONTROL, "Control+"),
        (ALT, "Alt+"),
        (META, "Meta+"),
    ] {
        if modifiers & bit != 0 {
            shortcut.push_str(name);
        }
    }
    shortcut.push_str(code);
    let Some((_, found)) = MAC_COMMANDS.iter().find(|(name, _)| *name == shortcut) else {
        return Vec::new();
    };
    // Text insertion comes from the key event's text; Chrome wants the selector without ':'.
    found
        .iter()
        .filter(|c| !c.starts_with("insert"))
        .map(|c| &c[..c.len() - 1])
        .collect()
}

/// Whether a single character can be typed as a key press (it is in the US layout), as Playwright's `keyboard.type` decides between press and insertText.
pub fn typable(c: char) -> bool {
    lookup(c.encode_utf8(&mut [0; 4])).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(
        key: &str,
        code: &'static str,
        key_code: u32,
        text: &str,
        location: u32,
    ) -> KeyDescription {
        KeyDescription {
            key: key.into(),
            code,
            key_code,
            text: text.into(),
            location,
        }
    }

    #[test]
    fn enter_types_a_carriage_return() {
        assert_eq!(describe("Enter", 0), Ok(d("Enter", "Enter", 13, "\r", 0)));
        assert_eq!(describe("\n", 0), Ok(d("Enter", "Enter", 13, "\r", 0)));
    }

    #[test]
    fn characters_map_to_their_key() {
        assert_eq!(describe("a", 0), Ok(d("a", "KeyA", 65, "a", 0)));
        assert_eq!(describe("A", 0), Ok(d("A", "KeyA", 65, "A", 0)));
        assert_eq!(describe("+", 0), Ok(d("+", "Equal", 187, "+", 0)));
    }

    #[test]
    fn shift_switches_codes_but_not_characters() {
        assert_eq!(describe("KeyA", SHIFT), Ok(d("A", "KeyA", 65, "A", 0)));
        assert_eq!(describe("Digit1", SHIFT), Ok(d("!", "Digit1", 49, "!", 0)));
        // Playwright: only the code entry carries a shifted form.
        assert_eq!(describe("a", SHIFT), Ok(d("a", "KeyA", 65, "a", 0)));
    }

    #[test]
    fn shortcuts_type_nothing() {
        assert_eq!(describe("a", CONTROL), Ok(d("a", "KeyA", 65, "", 0)));
        assert_eq!(
            describe("KeyA", CONTROL | SHIFT),
            Ok(d("A", "KeyA", 65, "", 0))
        );
    }

    #[test]
    fn numpad_keys_are_keypad_located() {
        assert_eq!(describe("Numpad1", 0), Ok(d("End", "Numpad1", 35, "", 3)));
        assert_eq!(
            describe("Numpad1", SHIFT),
            Ok(d("1", "Numpad1", 97, "1", 3))
        );
        assert_eq!(
            describe("NumpadEnter", 0),
            Ok(d("Enter", "NumpadEnter", 13, "\r", 3))
        );
        // "/" is the Slash key, not the numpad one.
        assert_eq!(describe("/", 0).unwrap().code, "Slash");
    }

    #[test]
    fn modifiers_send_their_key_code_without_location() {
        assert_eq!(describe("Shift", 0), Ok(d("Shift", "ShiftLeft", 16, "", 1)));
        assert_eq!(
            describe("ControlRight", 0),
            Ok(d("Control", "ControlRight", 17, "", 2))
        );
        assert_eq!(modifier("ShiftRight"), Some(SHIFT));
        assert_eq!(modifier("Alt"), Some(ALT));
        assert_eq!(modifier("a"), None);
        assert_eq!(modifier_on("ControlOrMeta", true), Some(META));
        assert_eq!(modifier_on("ControlOrMeta", false), Some(CONTROL));
        assert_eq!(
            describe_on("ControlOrMeta", 0, true).unwrap().code,
            "MetaLeft"
        );
    }

    #[test]
    fn split_follows_playwright() {
        assert_eq!(
            split("Control+Shift+A"),
            Ok(vec!["Control".into(), "Shift".into(), "A".into()])
        );
        assert_eq!(split("Control++"), Ok(vec!["Control".into(), "+".into()]));
        assert_eq!(split("+"), Ok(vec!["+".into()]));
        assert_eq!(split("Shift+"), Err("Unknown key: \"\"".into()));
        assert_eq!(split("Control+Foo"), Err("Unknown key: \"Foo\"".into()));
    }

    #[test]
    fn unknown_key_is_reported() {
        assert_eq!(describe("Foo", 0), Err("Unknown key: \"Foo\"".into()));
    }

    #[test]
    fn mac_commands() {
        assert_eq!(commands_on(META, "KeyA", true), ["selectAll"]);
        assert_eq!(commands_on(SHIFT | META, "KeyZ", true), ["redo"]);
        // insert* selectors are left to the event's text.
        assert_eq!(commands_on(CONTROL, "KeyO", true), ["moveBackward"]);
        assert!(commands_on(0, "Enter", true).is_empty());
        assert!(commands_on(META, "KeyA", false).is_empty());
    }

    #[test]
    fn typable_characters() {
        assert!(typable('a'));
        assert!(typable('~'));
        assert!(typable('\n'));
        assert!(!typable('é'));
        assert!(!typable('\t'));
    }
}
