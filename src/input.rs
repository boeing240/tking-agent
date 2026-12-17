use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Lowercase Latin letter of a Ctrl+letter shortcut. On Windows crossterm
/// reports the character of the active keyboard layout, so with the Russian
/// layout Ctrl+F arrives as `Char('а')`; the physical QWERTY position is
/// mapped back here.
pub fn ctrl_letter(key: &KeyEvent) -> Option<char> {
    if !key.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    let KeyCode::Char(ch) = key.code else {
        return None;
    };
    let lower = ch.to_lowercase().next()?;
    let latin = match lower {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'ф' => 'a',
        'ы' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        other => other,
    };
    Some(latin)
}
