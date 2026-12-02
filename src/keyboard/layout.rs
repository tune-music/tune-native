//! Раскладка клавиш: физическая матрица 6×22, сопоставление кириллицы/латиницы,
//! парсинг имён светодиодов OpenRGB и коды VirtualKey для Windows Dynamic Lighting.

pub const GRID_ROWS: usize = 6;
pub const GRID_COLS: usize = 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum KeyId {
    A = 0,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    D0,
    D1,
    D2,
    D3,
    D4,
    D5,
    D6,
    D7,
    D8,
    D9,
    Grave,
    Minus,
    Equal,
    LeftBracket,
    RightBracket,
    Backslash,
    Semicolon,
    Apostrophe,
    Comma,
    Period,
    Slash,
    Space,
    Enter,
    Backspace,
    Tab,
    Esc,
}

impl KeyId {
    pub const COUNT: usize = 52;

    pub const ALL: [KeyId; Self::COUNT] = [
        KeyId::A,
        KeyId::B,
        KeyId::C,
        KeyId::D,
        KeyId::E,
        KeyId::F,
        KeyId::G,
        KeyId::H,
        KeyId::I,
        KeyId::J,
        KeyId::K,
        KeyId::L,
        KeyId::M,
        KeyId::N,
        KeyId::O,
        KeyId::P,
        KeyId::Q,
        KeyId::R,
        KeyId::S,
        KeyId::T,
        KeyId::U,
        KeyId::V,
        KeyId::W,
        KeyId::X,
        KeyId::Y,
        KeyId::Z,
        KeyId::D0,
        KeyId::D1,
        KeyId::D2,
        KeyId::D3,
        KeyId::D4,
        KeyId::D5,
        KeyId::D6,
        KeyId::D7,
        KeyId::D8,
        KeyId::D9,
        KeyId::Grave,
        KeyId::Minus,
        KeyId::Equal,
        KeyId::LeftBracket,
        KeyId::RightBracket,
        KeyId::Backslash,
        KeyId::Semicolon,
        KeyId::Apostrophe,
        KeyId::Comma,
        KeyId::Period,
        KeyId::Slash,
        KeyId::Space,
        KeyId::Enter,
        KeyId::Backspace,
        KeyId::Tab,
        KeyId::Esc,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Переводит символ текста (русская ЙЦУКЕН и латиница QWERTY, цифры и знаки) в физическую клавишу.
pub fn char_to_key(c: char) -> Option<KeyId> {
    let lower = c.to_lowercase().next()?;
    match lower {
        'a' => Some(KeyId::A),
        'b' => Some(KeyId::B),
        'c' => Some(KeyId::C),
        'd' => Some(KeyId::D),
        'e' => Some(KeyId::E),
        'f' => Some(KeyId::F),
        'g' => Some(KeyId::G),
        'h' => Some(KeyId::H),
        'i' => Some(KeyId::I),
        'j' => Some(KeyId::J),
        'k' => Some(KeyId::K),
        'l' => Some(KeyId::L),
        'm' => Some(KeyId::M),
        'n' => Some(KeyId::N),
        'o' => Some(KeyId::O),
        'p' => Some(KeyId::P),
        'q' => Some(KeyId::Q),
        'r' => Some(KeyId::R),
        's' => Some(KeyId::S),
        't' => Some(KeyId::T),
        'u' => Some(KeyId::U),
        'v' => Some(KeyId::V),
        'w' => Some(KeyId::W),
        'x' => Some(KeyId::X),
        'y' => Some(KeyId::Y),
        'z' => Some(KeyId::Z),
        '0' => Some(KeyId::D0),
        '1' => Some(KeyId::D1),
        '2' => Some(KeyId::D2),
        '3' => Some(KeyId::D3),
        '4' => Some(KeyId::D4),
        '5' => Some(KeyId::D5),
        '6' => Some(KeyId::D6),
        '7' => Some(KeyId::D7),
        '8' => Some(KeyId::D8),
        '9' => Some(KeyId::D9),
        ' ' => Some(KeyId::Space),
        '-' | '—' | '–' => Some(KeyId::Minus),
        '=' | '+' => Some(KeyId::Equal),
        '`' | '~' => Some(KeyId::Grave),
        '[' | '{' => Some(KeyId::LeftBracket),
        ']' | '}' => Some(KeyId::RightBracket),
        '\\' | '|' => Some(KeyId::Backslash),
        ';' | ':' => Some(KeyId::Semicolon),
        '\'' | '"' => Some(KeyId::Apostrophe),
        ',' | '<' => Some(KeyId::Comma),
        '.' | '>' => Some(KeyId::Period),
        '/' | '?' => Some(KeyId::Slash),
        // Русская раскладка ЙЦУКЕН.
        'й' => Some(KeyId::Q),
        'ц' => Some(KeyId::W),
        'у' => Some(KeyId::E),
        'к' => Some(KeyId::R),
        'е' => Some(KeyId::T),
        'н' => Some(KeyId::Y),
        'г' => Some(KeyId::U),
        'ш' => Some(KeyId::I),
        'щ' => Some(KeyId::O),
        'з' => Some(KeyId::P),
        'х' => Some(KeyId::LeftBracket),
        'ъ' => Some(KeyId::RightBracket),
        'ф' => Some(KeyId::A),
        'ы' => Some(KeyId::S),
        'в' => Some(KeyId::D),
        'а' => Some(KeyId::F),
        'п' => Some(KeyId::G),
        'р' => Some(KeyId::H),
        'о' => Some(KeyId::J),
        'л' => Some(KeyId::K),
        'д' => Some(KeyId::L),
        'ж' => Some(KeyId::Semicolon),
        'э' => Some(KeyId::Apostrophe),
        'я' => Some(KeyId::Z),
        'ч' => Some(KeyId::X),
        'с' => Some(KeyId::C),
        'м' => Some(KeyId::V),
        'и' => Some(KeyId::B),
        'т' => Some(KeyId::N),
        'ь' => Some(KeyId::M),
        'б' => Some(KeyId::Comma),
        'ю' => Some(KeyId::Period),
        'ё' => Some(KeyId::Grave),
        _ => None,
    }
}

/// Позиция клавиши в сетке 6×22 (совместимо с Razer Chroma SDK и ANSI-клавиатурами).
pub const fn key_grid_pos(key: KeyId) -> (usize, usize) {
    match key {
        KeyId::Esc => (0, 1),
        KeyId::Grave => (1, 1),
        KeyId::D1 => (1, 2),
        KeyId::D2 => (1, 3),
        KeyId::D3 => (1, 4),
        KeyId::D4 => (1, 5),
        KeyId::D5 => (1, 6),
        KeyId::D6 => (1, 7),
        KeyId::D7 => (1, 8),
        KeyId::D8 => (1, 9),
        KeyId::D9 => (1, 10),
        KeyId::D0 => (1, 11),
        KeyId::Minus => (1, 12),
        KeyId::Equal => (1, 13),
        KeyId::Backspace => (1, 14),
        KeyId::Tab => (2, 1),
        KeyId::Q => (2, 2),
        KeyId::W => (2, 3),
        KeyId::E => (2, 4),
        KeyId::R => (2, 5),
        KeyId::T => (2, 6),
        KeyId::Y => (2, 7),
        KeyId::U => (2, 8),
        KeyId::I => (2, 9),
        KeyId::O => (2, 10),
        KeyId::P => (2, 11),
        KeyId::LeftBracket => (2, 12),
        KeyId::RightBracket => (2, 13),
        KeyId::Backslash => (2, 14),
        KeyId::A => (3, 2),
        KeyId::S => (3, 3),
        KeyId::D => (3, 4),
        KeyId::F => (3, 5),
        KeyId::G => (3, 6),
        KeyId::H => (3, 7),
        KeyId::J => (3, 8),
        KeyId::K => (3, 9),
        KeyId::L => (3, 10),
        KeyId::Semicolon => (3, 11),
        KeyId::Apostrophe => (3, 12),
        KeyId::Enter => (3, 14),
        KeyId::Z => (4, 3),
        KeyId::X => (4, 4),
        KeyId::C => (4, 5),
        KeyId::V => (4, 6),
        KeyId::B => (4, 7),
        KeyId::N => (4, 8),
        KeyId::M => (4, 9),
        KeyId::Comma => (4, 10),
        KeyId::Period => (4, 11),
        KeyId::Slash => (4, 12),
        KeyId::Space => (5, 7),
    }
}

/// Разбирает имя светодиода OpenRGB (например `"Key: Q"`, `"Key: Left Bracket"`, `"Key: Space"`).
pub fn parse_openrgb_led_name(name: &str) -> Option<KeyId> {
    let mut s = name.trim().to_ascii_lowercase();
    for prefix in ["key:", "key ", "led:", "led "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
            break;
        }
    }
    match s.as_str() {
        "a" => Some(KeyId::A),
        "b" => Some(KeyId::B),
        "c" => Some(KeyId::C),
        "d" => Some(KeyId::D),
        "e" => Some(KeyId::E),
        "f" => Some(KeyId::F),
        "g" => Some(KeyId::G),
        "h" => Some(KeyId::H),
        "i" => Some(KeyId::I),
        "j" => Some(KeyId::J),
        "k" => Some(KeyId::K),
        "l" => Some(KeyId::L),
        "m" => Some(KeyId::M),
        "n" => Some(KeyId::N),
        "o" => Some(KeyId::O),
        "p" => Some(KeyId::P),
        "q" => Some(KeyId::Q),
        "r" => Some(KeyId::R),
        "s" => Some(KeyId::S),
        "t" => Some(KeyId::T),
        "u" => Some(KeyId::U),
        "v" => Some(KeyId::V),
        "w" => Some(KeyId::W),
        "x" => Some(KeyId::X),
        "y" => Some(KeyId::Y),
        "z" => Some(KeyId::Z),
        "0" => Some(KeyId::D0),
        "1" => Some(KeyId::D1),
        "2" => Some(KeyId::D2),
        "3" => Some(KeyId::D3),
        "4" => Some(KeyId::D4),
        "5" => Some(KeyId::D5),
        "6" => Some(KeyId::D6),
        "7" => Some(KeyId::D7),
        "8" => Some(KeyId::D8),
        "9" => Some(KeyId::D9),
        "space" | "spacebar" | "space bar" => Some(KeyId::Space),
        "[" | "left bracket" | "lbracket" | "open bracket" => Some(KeyId::LeftBracket),
        "]" | "right bracket" | "rbracket" | "close bracket" => Some(KeyId::RightBracket),
        "\\" | "backslash" => Some(KeyId::Backslash),
        ";" | "semicolon" => Some(KeyId::Semicolon),
        "'" | "apostrophe" | "quote" | "single quote" => Some(KeyId::Apostrophe),
        "," | "comma" => Some(KeyId::Comma),
        "." | "period" | "dot" => Some(KeyId::Period),
        "/" | "slash" | "forward slash" => Some(KeyId::Slash),
        "`" | "~" | "grave" | "tilde" | "grave accent" => Some(KeyId::Grave),
        "-" | "minus" | "hyphen" => Some(KeyId::Minus),
        "=" | "equals" | "equal" => Some(KeyId::Equal),
        "enter" | "return" => Some(KeyId::Enter),
        "backspace" | "back space" => Some(KeyId::Backspace),
        "tab" => Some(KeyId::Tab),
        "escape" | "esc" => Some(KeyId::Esc),
        _ => None,
    }
}

/// Код `Windows.System.VirtualKey` для `LampArray::GetIndicesForKey`.
pub const fn key_to_virtual_key(key: KeyId) -> u32 {
    match key {
        KeyId::A => 65,
        KeyId::B => 66,
        KeyId::C => 67,
        KeyId::D => 68,
        KeyId::E => 69,
        KeyId::F => 70,
        KeyId::G => 71,
        KeyId::H => 72,
        KeyId::I => 73,
        KeyId::J => 74,
        KeyId::K => 75,
        KeyId::L => 76,
        KeyId::M => 77,
        KeyId::N => 78,
        KeyId::O => 79,
        KeyId::P => 80,
        KeyId::Q => 81,
        KeyId::R => 82,
        KeyId::S => 83,
        KeyId::T => 84,
        KeyId::U => 85,
        KeyId::V => 86,
        KeyId::W => 87,
        KeyId::X => 88,
        KeyId::Y => 89,
        KeyId::Z => 90,
        KeyId::D0 => 48,
        KeyId::D1 => 49,
        KeyId::D2 => 50,
        KeyId::D3 => 51,
        KeyId::D4 => 52,
        KeyId::D5 => 53,
        KeyId::D6 => 54,
        KeyId::D7 => 55,
        KeyId::D8 => 56,
        KeyId::D9 => 57,
        KeyId::Grave => 192,
        KeyId::Minus => 189,
        KeyId::Equal => 187,
        KeyId::LeftBracket => 219,
        KeyId::RightBracket => 221,
        KeyId::Backslash => 220,
        KeyId::Semicolon => 186,
        KeyId::Apostrophe => 222,
        KeyId::Comma => 188,
        KeyId::Period => 190,
        KeyId::Slash => 191,
        KeyId::Space => 32,
        KeyId::Enter => 13,
        KeyId::Backspace => 8,
        KeyId::Tab => 9,
        KeyId::Esc => 27,
    }
}

/// Переводит стандартный код клавиши USB HID (Usage ID клавиатуры, 4..=56) в `KeyId`.
pub const fn hid_usage_to_key(usage: u8) -> Option<KeyId> {
    match usage {
        4 => Some(KeyId::A),
        5 => Some(KeyId::B),
        6 => Some(KeyId::C),
        7 => Some(KeyId::D),
        8 => Some(KeyId::E),
        9 => Some(KeyId::F),
        10 => Some(KeyId::G),
        11 => Some(KeyId::H),
        12 => Some(KeyId::I),
        13 => Some(KeyId::J),
        14 => Some(KeyId::K),
        15 => Some(KeyId::L),
        16 => Some(KeyId::M),
        17 => Some(KeyId::N),
        18 => Some(KeyId::O),
        19 => Some(KeyId::P),
        20 => Some(KeyId::Q),
        21 => Some(KeyId::R),
        22 => Some(KeyId::S),
        23 => Some(KeyId::T),
        24 => Some(KeyId::U),
        25 => Some(KeyId::V),
        26 => Some(KeyId::W),
        27 => Some(KeyId::X),
        28 => Some(KeyId::Y),
        29 => Some(KeyId::Z),
        30 => Some(KeyId::D1),
        31 => Some(KeyId::D2),
        32 => Some(KeyId::D3),
        33 => Some(KeyId::D4),
        34 => Some(KeyId::D5),
        35 => Some(KeyId::D6),
        36 => Some(KeyId::D7),
        37 => Some(KeyId::D8),
        38 => Some(KeyId::D9),
        39 => Some(KeyId::D0),
        40 => Some(KeyId::Enter),
        41 => Some(KeyId::Esc),
        42 => Some(KeyId::Backspace),
        43 => Some(KeyId::Tab),
        44 => Some(KeyId::Space),
        45 => Some(KeyId::Minus),
        46 => Some(KeyId::Equal),
        47 => Some(KeyId::LeftBracket),
        48 => Some(KeyId::RightBracket),
        49 => Some(KeyId::Backslash),
        51 => Some(KeyId::Semicolon),
        52 => Some(KeyId::Apostrophe),
        53 => Some(KeyId::Grave),
        54 => Some(KeyId::Comma),
        55 => Some(KeyId::Period),
        56 => Some(KeyId::Slash),
        _ => None,
    }
}

/// Клавиша для предпросмотра ANSI TKL в настройках. Ширина и X заданы в условных единицах (всего 18.5).
#[derive(Clone, Copy, Debug)]
pub struct PreviewKey {
    pub row: usize,
    pub x: f32,
    pub w: f32,
    pub en: &'static str,
    pub ru: &'static str,
    pub key_id: Option<KeyId>,
}

pub const PREVIEW_UNITS_W: f32 = 18.5;

const fn pk(row: usize, _col: usize, x: f32, w: f32, en: &'static str, ru: &'static str, key_id: Option<KeyId>) -> PreviewKey {
    PreviewKey { row, x, w, en, ru, key_id }
}

static PREVIEW_KEYS: &[PreviewKey] = &[
    // Ряд 0: функциональный + навигация
    pk(0, 1, 0.0, 1.0, "Esc", "", Some(KeyId::Esc)),
    pk(0, 2, 2.0, 1.0, "F1", "", None),
    pk(0, 3, 3.0, 1.0, "F2", "", None),
    pk(0, 4, 4.0, 1.0, "F3", "", None),
    pk(0, 5, 5.0, 1.0, "F4", "", None),
    pk(0, 6, 6.5, 1.0, "F5", "", None),
    pk(0, 7, 7.5, 1.0, "F6", "", None),
    pk(0, 8, 8.5, 1.0, "F7", "", None),
    pk(0, 9, 9.5, 1.0, "F8", "", None),
    pk(0, 10, 11.0, 1.0, "F9", "", None),
    pk(0, 11, 12.0, 1.0, "F10", "", None),
    pk(0, 12, 13.0, 1.0, "F11", "", None),
    pk(0, 13, 14.0, 1.0, "F12", "", None),
    pk(0, 15, 15.5, 1.0, "Prt", "", None),
    pk(0, 16, 16.5, 1.0, "Scr", "", None),
    pk(0, 17, 17.5, 1.0, "Pau", "", None),
    // Ряд 1: цифры
    pk(1, 1, 0.0, 1.0, "`", "Ё", Some(KeyId::Grave)),
    pk(1, 2, 1.0, 1.0, "1", "", Some(KeyId::D1)),
    pk(1, 3, 2.0, 1.0, "2", "", Some(KeyId::D2)),
    pk(1, 4, 3.0, 1.0, "3", "", Some(KeyId::D3)),
    pk(1, 5, 4.0, 1.0, "4", "", Some(KeyId::D4)),
    pk(1, 6, 5.0, 1.0, "5", "", Some(KeyId::D5)),
    pk(1, 7, 6.0, 1.0, "6", "", Some(KeyId::D6)),
    pk(1, 8, 7.0, 1.0, "7", "", Some(KeyId::D7)),
    pk(1, 9, 8.0, 1.0, "8", "", Some(KeyId::D8)),
    pk(1, 10, 9.0, 1.0, "9", "", Some(KeyId::D9)),
    pk(1, 11, 10.0, 1.0, "0", "", Some(KeyId::D0)),
    pk(1, 12, 11.0, 1.0, "-", "", Some(KeyId::Minus)),
    pk(1, 13, 12.0, 1.0, "=", "", Some(KeyId::Equal)),
    pk(1, 14, 13.0, 2.0, "←", "", Some(KeyId::Backspace)),
    pk(1, 15, 15.5, 1.0, "Ins", "", None),
    pk(1, 16, 16.5, 1.0, "Hom", "", None),
    pk(1, 17, 17.5, 1.0, "PgU", "", None),
    // Ряд 2: QWERTY / ЙЦУКЕН
    pk(2, 1, 0.0, 1.5, "Tab", "", Some(KeyId::Tab)),
    pk(2, 2, 1.5, 1.0, "Q", "Й", Some(KeyId::Q)),
    pk(2, 3, 2.5, 1.0, "W", "Ц", Some(KeyId::W)),
    pk(2, 4, 3.5, 1.0, "E", "У", Some(KeyId::E)),
    pk(2, 5, 4.5, 1.0, "R", "К", Some(KeyId::R)),
    pk(2, 6, 5.5, 1.0, "T", "Е", Some(KeyId::T)),
    pk(2, 7, 6.5, 1.0, "Y", "Н", Some(KeyId::Y)),
    pk(2, 8, 7.5, 1.0, "U", "Г", Some(KeyId::U)),
    pk(2, 9, 8.5, 1.0, "I", "Ш", Some(KeyId::I)),
    pk(2, 10, 9.5, 1.0, "O", "Щ", Some(KeyId::O)),
    pk(2, 11, 10.5, 1.0, "P", "З", Some(KeyId::P)),
    pk(2, 12, 11.5, 1.0, "[", "Х", Some(KeyId::LeftBracket)),
    pk(2, 13, 12.5, 1.0, "]", "Ъ", Some(KeyId::RightBracket)),
    pk(2, 14, 13.5, 1.5, "\\", "", Some(KeyId::Backslash)),
    pk(2, 15, 15.5, 1.0, "Del", "", None),
    pk(2, 16, 16.5, 1.0, "End", "", None),
    pk(2, 17, 17.5, 1.0, "PgD", "", None),
    // Ряд 3: ASDF / ФЫВА
    pk(3, 1, 0.0, 1.75, "Caps", "", None),
    pk(3, 2, 1.75, 1.0, "A", "Ф", Some(KeyId::A)),
    pk(3, 3, 2.75, 1.0, "S", "Ы", Some(KeyId::S)),
    pk(3, 4, 3.75, 1.0, "D", "В", Some(KeyId::D)),
    pk(3, 5, 4.75, 1.0, "F", "А", Some(KeyId::F)),
    pk(3, 6, 5.75, 1.0, "G", "П", Some(KeyId::G)),
    pk(3, 7, 6.75, 1.0, "H", "Р", Some(KeyId::H)),
    pk(3, 8, 7.75, 1.0, "J", "О", Some(KeyId::J)),
    pk(3, 9, 8.75, 1.0, "K", "Л", Some(KeyId::K)),
    pk(3, 10, 9.75, 1.0, "L", "Д", Some(KeyId::L)),
    pk(3, 11, 10.75, 1.0, ";", "Ж", Some(KeyId::Semicolon)),
    pk(3, 12, 11.75, 1.0, "'", "Э", Some(KeyId::Apostrophe)),
    pk(3, 14, 12.75, 2.25, "Enter", "", Some(KeyId::Enter)),
    // Ряд 4: ZXCV / ЯЧСМ
    pk(4, 1, 0.0, 2.25, "Shift", "", None),
    pk(4, 3, 2.25, 1.0, "Z", "Я", Some(KeyId::Z)),
    pk(4, 4, 3.25, 1.0, "X", "Ч", Some(KeyId::X)),
    pk(4, 5, 4.25, 1.0, "C", "С", Some(KeyId::C)),
    pk(4, 6, 5.25, 1.0, "V", "М", Some(KeyId::V)),
    pk(4, 7, 6.25, 1.0, "B", "И", Some(KeyId::B)),
    pk(4, 8, 7.25, 1.0, "N", "Т", Some(KeyId::N)),
    pk(4, 9, 8.25, 1.0, "M", "Ь", Some(KeyId::M)),
    pk(4, 10, 9.25, 1.0, ",", "Б", Some(KeyId::Comma)),
    pk(4, 11, 10.25, 1.0, ".", "Ю", Some(KeyId::Period)),
    pk(4, 12, 11.25, 1.0, "/", ".", Some(KeyId::Slash)),
    pk(4, 14, 12.25, 2.75, "Shift", "", None),
    pk(4, 16, 16.5, 1.0, "↑", "", None),
    // Ряд 5: пробел и стрелки
    pk(5, 1, 0.0, 1.25, "Ctrl", "", None),
    pk(5, 2, 1.25, 1.25, "Win", "", None),
    pk(5, 3, 2.5, 1.25, "Alt", "", None),
    pk(5, 7, 3.75, 6.25, "", "", Some(KeyId::Space)),
    pk(5, 11, 10.0, 1.25, "Alt", "", None),
    pk(5, 12, 11.25, 1.25, "Fn", "", None),
    pk(5, 13, 12.5, 1.25, "Menu", "", None),
    pk(5, 14, 13.75, 1.25, "Ctrl", "", None),
    pk(5, 15, 15.5, 1.0, "←", "", None),
    pk(5, 16, 16.5, 1.0, "↓", "", None),
    pk(5, 17, 17.5, 1.0, "→", "", None),
];

pub fn preview_layout() -> &'static [PreviewKey] {
    PREVIEW_KEYS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_cyrillic_and_latin() {
        assert_eq!(char_to_key('п'), Some(KeyId::G));
        assert_eq!(char_to_key('р'), Some(KeyId::H));
        assert_eq!(char_to_key('и'), Some(KeyId::B));
        assert_eq!(char_to_key('в'), Some(KeyId::D));
        assert_eq!(char_to_key('е'), Some(KeyId::T));
        assert_eq!(char_to_key('т'), Some(KeyId::N));
        assert_eq!(char_to_key('A'), Some(KeyId::A));
        assert_eq!(char_to_key(' '), Some(KeyId::Space));
        assert_eq!(char_to_key('ё'), Some(KeyId::Grave));
        assert_eq!(char_to_key('х'), Some(KeyId::LeftBracket));
        assert_eq!(char_to_key('ю'), Some(KeyId::Period));
    }

    #[test]
    fn parses_openrgb_led_names() {
        assert_eq!(parse_openrgb_led_name("Key: Q"), Some(KeyId::Q));
        assert_eq!(parse_openrgb_led_name("Key: ["), Some(KeyId::LeftBracket));
        assert_eq!(parse_openrgb_led_name("Key: Left Bracket"), Some(KeyId::LeftBracket));
        assert_eq!(parse_openrgb_led_name("Key: Space"), Some(KeyId::Space));
        assert_eq!(parse_openrgb_led_name("key: 5"), Some(KeyId::D5));
        assert_eq!(parse_openrgb_led_name("Key: Escape"), Some(KeyId::Esc));
        assert_eq!(parse_openrgb_led_name("Logo LED"), None);
    }

    #[test]
    fn maps_hid_usages() {
        assert_eq!(hid_usage_to_key(4), Some(KeyId::A));
        assert_eq!(hid_usage_to_key(29), Some(KeyId::Z));
        assert_eq!(hid_usage_to_key(30), Some(KeyId::D1));
        assert_eq!(hid_usage_to_key(39), Some(KeyId::D0));
        assert_eq!(hid_usage_to_key(41), Some(KeyId::Esc));
        assert_eq!(hid_usage_to_key(44), Some(KeyId::Space));
        assert_eq!(hid_usage_to_key(47), Some(KeyId::LeftBracket));
        assert_eq!(hid_usage_to_key(51), Some(KeyId::Semicolon));
    }
}
