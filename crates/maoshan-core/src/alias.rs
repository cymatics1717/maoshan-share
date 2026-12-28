//! Random device alias in the spirit of Docker container names and
//! Ubuntu version names, rendered Title-Case with a space (no underscore):
//! `Brave Turing`, `Clever Hopper`, `Magical Kepler`.
//!
//! The alias is purely the human-readable device name shown to peers; the
//! stable identity remains the device id + Ed25519 fingerprint.

const ADJECTIVES: &[&str] = &[
    "admiring",
    "adoring",
    "affectionate",
    "agitated",
    "amazing",
    "angry",
    "awesome",
    "blissful",
    "brave",
    "busy",
    "charming",
    "clever",
    "confident",
    "crazy",
    "dazzling",
    "determined",
    "distracted",
    "dreamy",
    "eager",
    "ecstatic",
    "elastic",
    "festive",
    "friendly",
    "funny",
    "gallant",
    "gifted",
    "goofy",
    "happy",
    "hardcore",
    "heuristic",
    "hopeful",
    "hungry",
    "infallible",
    "inspiring",
    "jolly",
    "jovial",
    "keen",
    "kind",
    "laughing",
    "loving",
    "lucid",
    "magical",
    "mystic",
    "nervous",
    "nice",
    "nifty",
    "nostalgic",
    "objective",
    "optimistic",
    "peaceful",
    "pedantic",
    "pensive",
    "practical",
    "relaxed",
    "reverent",
    "romantic",
    "serious",
    "sharp",
    "silly",
    "sleepy",
    "stern",
    "strange",
    "sweet",
    "tender",
    "thirsty",
    "trusting",
    "unruffled",
    "upbeat",
    "vibrant",
    "vigilant",
    "vigorous",
    "wizardly",
    "wonderful",
    "zealous",
    "zen",
];

const SCIENTISTS: &[&str] = &[
    "almeida",
    "allen",
    "archimedes",
    "austin",
    "babbage",
    "banach",
    "bardeen",
    "bell",
    "bohr",
    "booth",
    "borg",
    "braun",
    "buck",
    "burnell",
    "carson",
    "carver",
    "cerf",
    "clarke",
    "colden",
    "cori",
    "curie",
    "darwin",
    "davinci",
    "dewdney",
    "diffie",
    "dijkstra",
    "einstein",
    "elion",
    "ellison",
    "engelbart",
    "euclid",
    "faraday",
    "feistel",
    "feynman",
    "franklin",
    "gagarin",
    "galileo",
    "goldberg",
    "goldstine",
    "golick",
    "goodall",
    "gould",
    "guha",
    "haibt",
    "hamilton",
    "hawking",
    "heisenberg",
    "hellman",
    "hopper",
    "horner",
    "howes",
    "hughey",
    "hypatia",
    "ishizaka",
    "jang",
    "jemison",
    "jennings",
    "jepsen",
    "johnson",
    "joliot",
    "jones",
    "kalam",
    "kapitsa",
    "kare",
    "keller",
    "kepler",
    "khorana",
    "kilby",
    "kirch",
    "knuth",
    "kowalevski",
    "lalande",
    "lamarr",
    "lamport",
    "leakey",
    "leavitt",
    "lederberg",
    "lehmann",
    "leibniz",
    "liskov",
    "lovelace",
    "lumiere",
    "maheshwari",
    "margulis",
    "matsumoto",
    "maxwell",
    "mayer",
    "mccarthy",
    "mcclintock",
    "mclaren",
    "mclean",
    "mendeleev",
    "meitner",
    "meninsky",
    "mestorf",
    "mirzakhani",
    "morse",
    "murdock",
    "moser",
    "napier",
    "nash",
    "neumann",
    "newton",
    "nightingale",
    "nobel",
    "noether",
    "northcutt",
    "noyce",
    "panini",
    "pasteur",
    "payne",
    "perlman",
    "pike",
    "poincare",
    "poitras",
    "proskuriakova",
    "ptolemy",
    "raman",
    "ramanujan",
    "ride",
    "ritchie",
    "robinson",
    "roentgen",
    "rosalind",
    "saha",
    "sammet",
    "shaw",
    "shannon",
    "shirley",
    "shockley",
    "shtern",
    "sinoussi",
    "snyder",
    "solomon",
    "spence",
    "sutherland",
    "swanson",
    "swirles",
    "taussig",
    "tesla",
    "tharp",
    "tomkinson",
    "torvalds",
    "tu",
    "turing",
    "varahamihira",
    "vaughan",
    "visvesvaraya",
    "volta",
    "vonworlitzer",
    "wagner",
    "walker",
    "watson",
    "weil",
    "wiener",
    "wiles",
    "williams",
    "williamson",
    "wilson",
    "wing",
    "wirth",
    "wollstonecraft",
    "wright",
    "wu",
    "yalow",
    "yonath",
    "zhukovsky",
];

fn title(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn alias_from_indices(a: usize, b: usize) -> String {
    format!(
        "{} {}",
        title(ADJECTIVES[a % ADJECTIVES.len()]),
        title(SCIENTISTS[b % SCIENTISTS.len()])
    )
}

/// Generate a fresh random alias (OS randomness; WebCrypto on WASM).
pub fn random_alias() -> String {
    let mut buf = [0u8; 8];
    if crate::crypto::fill_random(&mut buf).is_ok() {
        let a = u16::from_le_bytes([buf[0], buf[1]]) as usize;
        let b = u16::from_le_bytes([buf[2], buf[3]]) as usize;
        return alias_from_indices(a, b);
    }
    // Fallback (practically unreachable): vary by time/pid.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seed = now ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    alias_from_indices(seed as usize, (seed >> 32) as usize)
}

/// True when `name` looks like a generated alias (`<Adjective> <Scientist>`,
/// Title Case — earlier underscore form accepted for migration).
pub fn is_auto_alias(name: &str) -> bool {
    let parts: Vec<String> = name
        .split([' ', '_'])
        .filter(|p| !p.is_empty())
        .map(|p| p.to_lowercase())
        .collect();
    match parts.as_slice() {
        [a, b] => ADJECTIVES.contains(&a.as_str()) && SCIENTISTS.contains(&b.as_str()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_alias_matches_pattern() {
        for _ in 0..32 {
            let a = random_alias();
            assert!(is_auto_alias(&a), "unexpected alias: {a}");
            assert!(!a.contains('_'), "alias must not contain underscore: {a}");
            let (adj, sci) = a.split_once(' ').unwrap();
            assert!(!adj.is_empty() && !sci.is_empty());
            assert!(adj.chars().next().unwrap().is_uppercase());
            assert!(sci.chars().next().unwrap().is_uppercase());
        }
        // Legacy underscore form still recognized (migration).
        assert!(is_auto_alias("brave_turing"));
    }

    #[test]
    fn custom_names_are_not_auto_aliases() {
        assert!(!is_auto_alias("my-laptop"));
        assert!(!is_auto_alias("张三的电脑"));
        assert!(!is_auto_alias("Brave Turing Extra"));
    }
}
