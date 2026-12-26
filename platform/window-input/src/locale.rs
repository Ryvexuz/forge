//! The languages that a computer is set to.

/// Names such as `de_AT.UTF-8` or `de-AT`, the most wanted first. Empty if the system does not say.
pub fn languages() -> Vec<String> {
    #[cfg(windows)]
    let own = windows_languages();
    #[cfg(target_os = "macos")]
    let own = mac_languages();
    #[cfg(not(any(windows, target_os = "macos")))]
    let own = Vec::new();
    if own.is_empty() {
        from_environment(|key| std::env::var(key).ok())
    } else {
        own
    }
}

/// As gettext does it: `LANGUAGE` is a list, but counts only if there is a language at all.
fn from_environment(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let given = |key| var(key).filter(|value| !value.is_empty());
    let one = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(given);
    let one = one.filter(|name| !matches!(name.split('.').next(), Some("C" | "POSIX")));
    let Some(one) = one else {
        return Vec::new();
    };
    let list = given("LANGUAGE").unwrap_or_default();
    let list = list.split(':').filter(|name| !name.is_empty());
    let mut out: Vec<String> = Vec::new();
    for name in list.chain([one.as_str()]) {
        if !out.iter().any(|known| known == name) {
            out.push(name.to_owned());
        }
    }
    out
}

#[cfg(windows)]
fn windows_languages() -> Vec<String> {
    /// Names such as `de-AT`, not numbers.
    const MUI_LANGUAGE_NAME: u32 = 8;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            flags: u32,
            count: *mut u32,
            names: *mut u16,
            length: *mut u32,
        ) -> i32;
    }
    let (mut count, mut length) = (0, 0);
    // SAFETY: Without a buffer it only writes how many letters it needs to the two numbers, which
    // live through the call.
    let asked = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            std::ptr::null_mut(),
            &mut length,
        )
    };
    if asked == 0 {
        return Vec::new();
    }
    let mut names = vec![0u16; length as usize];
    // SAFETY: The buffer has `length` letters, and all three live through the call.
    let read = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            names.as_mut_ptr(),
            &mut length,
        )
    };
    if read == 0 {
        return Vec::new();
    }
    let names = names.split(|letter| *letter == 0);
    let names = names.filter(|name| !name.is_empty());
    names.map(String::from_utf16_lossy).collect()
}

#[cfg(target_os = "macos")]
fn mac_languages() -> Vec<String> {
    let mut asked = std::process::Command::new("/usr/bin/defaults");
    let answer = asked.args(["read", "-g", "AppleLanguages"]).output();
    answer.map_or_else(
        |_| Vec::new(),
        |answer| from_list(&String::from_utf8_lossy(&answer.stdout)),
    )
}

/// `( "de-AT", en, )` with a line for each, as macOS writes lists.
#[cfg(any(target_os = "macos", test))]
fn from_list(list: &str) -> Vec<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let names = list.split(|c| !plain(c)).filter(|name| !name.is_empty());
    names.map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(given: &[(&str, &str)]) -> Vec<String> {
        from_environment(|key| {
            let own = given.iter().find(|(name, _)| *name == key);
            own.map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn the_environment_says_which_languages() {
        assert_eq!(found(&[("LANG", "de_AT.UTF-8")]), ["de_AT.UTF-8"]);
        assert_eq!(
            found(&[("LANG", "de_AT.UTF-8"), ("LC_ALL", "fr_FR")]),
            ["fr_FR"]
        );
        assert_eq!(
            found(&[("LANG", "de_AT"), ("LANGUAGE", "gsw:de_AT:en")]),
            ["gsw", "de_AT", "en"]
        );
        // Empty is the same as not there.
        assert_eq!(found(&[("LC_ALL", ""), ("LANG", "it")]), ["it"]);
        for none in [&[][..], &[("LANG", "C.UTF-8"), ("LANGUAGE", "de")]] {
            assert!(found(none).is_empty(), "{none:?}");
        }
    }

    #[test]
    fn a_list_of_macos_is_read() {
        let list = "(\n    \"de-AT\",\n    en,\n    \"zh-Hans-CN\"\n)\n";
        assert_eq!(from_list(list), ["de-AT", "en", "zh-Hans-CN"]);
    }
}
