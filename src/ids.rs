//! Record IDs, like `src_01m8qtdwp0f6z8p94yf18m8tf0`: a prefix for the kind of record, then 26
//! lowercase Crockford base32 characters. They're checked here, in the server's words, so a typo
//! or an ID of the wrong kind is caught before anything is sent.

pub const SOURCE: &str = "src";
pub const DESTINATION: &str = "dst";
pub const WEBHOOK: &str = "wh";

/// Every kind of ID, so a mix-up can say which kind it got.
const KINDS: [(&str, &str); 14] = [
    ("src", "a source"),
    ("dst", "a destination"),
    ("wh", "a webhook"),
    ("dlv", "a delivery"),
    ("att", "a delivery attempt"),
    ("conn", "a connection"),
    ("tok", "a CLI token"),
    ("app", "a connected app"),
    ("user", "a user"),
    ("inv", "an invite"),
    ("alert", "an alert"),
    ("audit", "an audit entry"),
    ("authcode", "a sign-in code"),
    ("authtok", "a sign-in token"),
];

const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const SUFFIX_LEN: usize = 26;

/// Whether `text` is an ID with `prefix`, and if not, what to pass instead.
pub fn check(text: &str, prefix: &str) -> Result<(), String> {
    let expected = noun(prefix).unwrap_or("an");
    match text.rsplit_once('_') {
        Some((found, suffix)) if decode(suffix).is_some() => match (found == prefix, noun(found)) {
            (true, _) => Ok(()),
            (false, Some(found)) => Err(format!("That's {found} ID. Pass {expected} ID, like {prefix}_…")),
            (false, None) => Err(format!("That isn't {expected} ID. Pass one like {prefix}_…")),
        },
        _ => Err(format!("That isn't {expected} ID. Pass one like {prefix}_…")),
    }
}

/// Whether `text` is an ID of any kind, rather than a name.
pub fn is_any(text: &str) -> bool {
    text.rsplit_once('_')
        .is_some_and(|(prefix, suffix)| noun(prefix).is_some() && decode(suffix).is_some())
}

/// The ID right after `id`, so that "before" it takes in `id` itself.
pub fn next(id: &str) -> Option<String> {
    let (prefix, suffix) = id.rsplit_once('_')?;
    let next = decode(suffix)?.checked_add(1)?;

    Some(format!("{prefix}_{}", encode(next)))
}

fn noun(prefix: &str) -> Option<&'static str> {
    KINDS.iter().find(|(known, _)| *known == prefix).map(|(_, noun)| *noun)
}

fn decode(suffix: &str) -> Option<u128> {
    if suffix.len() != SUFFIX_LEN || !suffix.starts_with(|first: char| ('0'..='7').contains(&first)) {
        return None;
    }

    suffix.bytes().try_fold(0u128, |value, byte| {
        let digit = ALPHABET.iter().position(|letter| *letter == byte)?;
        Some((value << 5) | digit as u128)
    })
}

fn encode(value: u128) -> String {
    (0..SUFFIX_LEN)
        .rev()
        .map(|index| ALPHABET[((value >> (5 * index)) & 31) as usize] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_an_id_of_the_kind_asked_for() {
        assert_eq!(check("src_01m8qtdwp0f6z8p94yf18m8tf0", SOURCE), Ok(()));
        assert_eq!(check("wh_00000000000000000000000000", WEBHOOK), Ok(()));
    }

    #[test]
    fn says_which_kind_an_id_of_another_kind_is() {
        assert_eq!(
            check("dst_01m8qtdxn8fej9xaw69mkc37sz", SOURCE).unwrap_err(),
            "That's a destination ID. Pass a source ID, like src_…"
        );
        assert_eq!(
            check("inv_01m8qtdxn8fej9xaw69mkc37sz", WEBHOOK).unwrap_err(),
            "That's an invite ID. Pass a webhook ID, like wh_…"
        );
    }

    #[test]
    fn says_what_an_id_looks_like_when_it_isnt_one() {
        for typo in [
            "42",
            "#42",
            "dst_01m8qtdxn8fej9xaw69mkc37s",
            "dst_01m8qtdxn8fej9xaw69mkc37sZ",
            "dst_81m8qtdxn8fej9xaw69mkc37sz",
            "dst_01m8qtdxn8fej9xaw69mkc37su",
            "xyz_01m8qtdxn8fej9xaw69mkc37sz",
            "Stripe",
        ] {
            assert_eq!(
                check(typo, DESTINATION).unwrap_err(),
                "That isn't a destination ID. Pass one like dst_…",
                "{typo}"
            );
        }
    }

    #[test]
    fn tells_ids_from_names() {
        assert!(is_any("dst_01m8qtdxn8fej9xaw69mkc37sz"));
        assert!(!is_any("Stripe"));
        assert!(!is_any("my_source"));
        assert!(!is_any("12"));
    }

    #[test]
    fn the_next_id_sorts_right_after() {
        let id = "wh_01m8tg8fsmeegv9dm2v41zzgsz";
        let next = next(id).unwrap();
        assert_eq!(next, "wh_01m8tg8fsmeegv9dm2v41zzgt0");
        assert!(next.as_str() > id);
        assert_eq!(
            encode(decode("01m8tg8fsmeegv9dm2v41zzgs0").unwrap()),
            "01m8tg8fsmeegv9dm2v41zzgs0"
        );
    }
}

// TEMPORARY: forced Clippy failure for the CI proof.
#[allow(dead_code)]
fn forced_ci_failure() {
    let unused = 1;
}
