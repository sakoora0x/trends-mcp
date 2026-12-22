//! Text normalisation, intent classification, localised question mining and
//! lightweight spam / off-topic heuristics. No regex engine and no external
//! dictionaries: everything here is deterministic and unit tested.

use std::collections::HashSet;
use std::sync::LazyLock;

use unicode_normalization::UnicodeNormalization;

/// Low-value words ignored when measuring topical overlap.
static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "a", "an", "and", "are", "as", "at", "be", "but", "by", "can", "do", "does", "for", "from", "how",
        "i", "in", "is", "it", "my", "of", "on", "or", "the", "to", "vs", "what", "when", "where", "which",
        "who", "why", "with", "you", "your", "best", "top", "guide", "tutorial",
    ]
    .into_iter()
    .collect()
});

/// Canonical form for de-duplication: lowercase, punctuation collapsed to single spaces.
pub fn normalize_query(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_space = true;
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Accent-folded, lowercase comparison form ("cómo" -> "como").
pub fn fold(text: &str) -> String {
    text.nfkd()
        .filter(|c| !is_combining(*c))
        .collect::<String>()
        .to_lowercase()
}

fn is_combining(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

pub fn slugify(text: &str) -> String {
    let folded = fold(text);
    let mut out = String::new();
    let mut dash = false;
    for ch in folded.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

pub fn tokenize(text: &str) -> Vec<String> {
    normalize_query(text)
        .split_whitespace()
        .filter(|w| w.chars().count() >= 2)
        .map(String::from)
        .collect()
}

pub fn content_tokens(text: &str) -> Vec<String> {
    tokenize(text)
        .into_iter()
        .filter(|w| !STOPWORDS.contains(w.as_str()))
        .collect()
}

pub fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

pub fn truncate_chars(text: &str, max: usize) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max {
        return cleaned;
    }
    let cut: String = cleaned.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

pub fn title_case(text: &str) -> String {
    let small = [
        "a", "an", "and", "as", "at", "but", "by", "for", "in", "of", "on", "or", "the", "to", "vs",
    ];
    text.split_whitespace()
        .enumerate()
        .map(|(i, w)| {
            let lower = w.to_lowercase();
            if i > 0 && small.contains(&lower.as_str()) {
                lower
            } else {
                let mut chars = lower.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub const ANGLES: [&str; 6] = [
    "how-to",
    "comparison",
    "listicle",
    "definition",
    "verdict",
    "news",
];

fn starts_any(text: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| {
        let p = p.trim();
        text == p || text.starts_with(&format!("{p} "))
    })
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

/// Classify the content angle of a query or headline. The first matching rule wins,
/// with specific intents (release-date news, comparison, definition) checked before
/// the broad how-to catch-all.
pub fn classify_angle(text: &str) -> Option<&'static str> {
    let t = normalize_query(text);
    if t.is_empty() {
        return None;
    }
    let padded = format!(" {t} ");

    // "when X released / launches / comes out" is a date question, not how-to.
    if t.starts_with("when ")
        && contains_any(
            &padded,
            &[
                " release",
                " released",
                " launch",
                " launches",
                " launched",
                " come out",
                " comes out",
                " came out",
                " available",
                " drop",
                " dropped",
                " announce",
                " announced",
            ],
        )
    {
        return Some("news");
    }
    if contains_any(
        &padded,
        &[
            " vs ",
            " versus ",
            " compared to ",
            " comparison ",
            " difference between ",
            " alternatives to ",
            " better than ",
        ],
    ) {
        return Some("comparison");
    }
    // A how/why/when/where/can question stays a how-to even when it contains
    // "explained"; that word only implies a definition without a procedural prefix.
    let procedural = starts_any(&t, &["how ", "why ", "when ", "where ", "can "]);
    if starts_any(
        &t,
        &[
            "what is",
            "what are",
            "what does",
            "what do",
            "who is",
            "who are",
            "who was",
        ],
    ) || contains_any(&padded, &[" meaning ", " definition "])
        || t.ends_with(" meaning")
        || t.ends_with(" definition")
        || (!procedural && (padded.contains(" explained ") || t.ends_with(" explained")))
    {
        return Some("definition");
    }
    if starts_any(
        &t,
        &[
            "is ", "are ", "was ", "were ", "does ", "do ", "did ", "should ", "will ", "would ", "could ",
        ],
    ) {
        return Some("verdict");
    }
    if starts_any(&t, &["how ", "why ", "when ", "where ", "can "])
        || contains_any(
            &padded,
            &[" tutorial ", " guide ", " steps ", " diy ", " recipe "],
        )
    {
        return Some("how-to");
    }
    if contains_any(
        &padded,
        &[
            " best ",
            " top ",
            " ideas ",
            " examples ",
            " tips ",
            " types of ",
            " list of ",
            " cheap ",
            " cheapest ",
        ],
    ) || starts_any(&t, &["best ", "top "])
    {
        return Some("listicle");
    }
    if contains_any(
        &padded,
        &[
            " news ",
            " update ",
            " updates ",
            " updated ",
            " release ",
            " releases ",
            " released ",
            " launch ",
            " launches ",
            " launched ",
            " announce ",
            " announced ",
            " leak ",
            " leaked ",
            " recall ",
            " lawsuit ",
            " 2025 ",
            " 2026 ",
            " 2027 ",
        ],
    ) || starts_any(&t, &["news ", "update", "release", "launch"])
    {
        return Some("news");
    }
    None
}

/// Question prefixes per UI language, with the angle each prefix implies.
/// "vs" closes every list and maps to comparison.
pub fn local_prefixes(lang: &str) -> Option<&'static [(&'static str, &'static str)]> {
    match lang {
        "pt" => Some(&[
            ("como", "how-to"),
            ("como fazer", "how-to"),
            ("por que", "how-to"),
            ("o que e", "definition"),
            ("quais sao", "definition"),
            ("quando", "how-to"),
            ("onde", "how-to"),
            ("qual", "comparison"),
            ("quanto custa", "how-to"),
            ("vale a pena", "verdict"),
            ("vs", "comparison"),
        ]),
        "es" => Some(&[
            ("como", "how-to"),
            ("por que", "how-to"),
            ("que es", "definition"),
            ("cuando", "how-to"),
            ("donde", "how-to"),
            ("cual", "comparison"),
            ("cuanto cuesta", "how-to"),
            ("vale la pena", "verdict"),
            ("se puede", "how-to"),
            ("vs", "comparison"),
        ]),
        "fr" => Some(&[
            ("comment", "how-to"),
            ("pourquoi", "how-to"),
            ("qu est ce que", "definition"),
            ("c est quoi", "definition"),
            ("quand", "how-to"),
            ("ou", "how-to"),
            ("quel", "comparison"),
            ("combien coute", "how-to"),
            ("est ce que", "verdict"),
            ("vs", "comparison"),
        ]),
        "de" => Some(&[
            ("wie", "how-to"),
            ("warum", "how-to"),
            ("was ist", "definition"),
            ("wann", "how-to"),
            ("wo", "how-to"),
            ("welche", "comparison"),
            ("was kostet", "how-to"),
            ("kann man", "how-to"),
            ("lohnt sich", "verdict"),
            ("vs", "comparison"),
        ]),
        "it" => Some(&[
            ("come", "how-to"),
            ("perche", "how-to"),
            ("cos e", "definition"),
            ("quando", "how-to"),
            ("dove", "how-to"),
            ("quale", "comparison"),
            ("quanto costa", "how-to"),
            ("si puo", "how-to"),
            ("conviene", "verdict"),
            ("vs", "comparison"),
        ]),
        "pl" => Some(&[
            ("jak", "how-to"),
            ("dlaczego", "how-to"),
            ("co to jest", "definition"),
            ("kiedy", "how-to"),
            ("gdzie", "how-to"),
            ("ile kosztuje", "how-to"),
            ("czy", "verdict"),
            ("ktory", "comparison"),
            ("vs", "comparison"),
        ]),
        "nl" => Some(&[
            ("hoe", "how-to"),
            ("waarom", "how-to"),
            ("wat is", "definition"),
            ("wanneer", "how-to"),
            ("waar", "how-to"),
            ("welke", "comparison"),
            ("hoeveel kost", "how-to"),
            ("kan je", "how-to"),
            ("vs", "comparison"),
        ]),
        "tr" => Some(&[
            ("nasil", "how-to"),
            ("neden", "how-to"),
            ("nedir", "definition"),
            ("ne zaman", "how-to"),
            ("nerede", "how-to"),
            ("hangi", "comparison"),
            ("kac para", "how-to"),
            ("deger mi", "verdict"),
            ("vs", "comparison"),
        ]),
        "id" => Some(&[
            ("bagaimana", "how-to"),
            ("kenapa", "how-to"),
            ("apa itu", "definition"),
            ("kapan", "how-to"),
            ("di mana", "how-to"),
            ("yang mana", "comparison"),
            ("berapa harga", "how-to"),
            ("apakah", "verdict"),
            ("vs", "comparison"),
        ]),
        "ru" => Some(&[
            ("kak", "how-to"),
            ("pochemu", "how-to"),
            ("chto takoe", "definition"),
            ("kogda", "how-to"),
            ("gde", "how-to"),
            ("kakoj", "comparison"),
            ("skolko stoit", "how-to"),
            ("stoit li", "verdict"),
            ("vs", "comparison"),
        ]),
        _ => None,
    }
}

pub const ENGLISH_PREFIXES: &[(&str, &str)] = &[
    ("how to", "how-to"),
    ("how do", "how-to"),
    ("how much", "how-to"),
    ("how long", "how-to"),
    ("why", "how-to"),
    ("what is", "definition"),
    ("what are", "definition"),
    ("when", "how-to"),
    ("where", "how-to"),
    ("which", "comparison"),
    ("can", "how-to"),
    ("should", "verdict"),
    ("is", "verdict"),
    ("does", "how-to"),
    ("vs", "comparison"),
];

pub fn question_prefixes(hl: &str) -> (&'static str, Vec<(&'static str, &'static str)>) {
    let lang = hl.split('-').next().unwrap_or("en").to_ascii_lowercase();
    match local_prefixes(&lang) {
        Some(list) => {
            // SAFETY-free: map to a &'static str by matching the handful of languages.
            let static_lang: &'static str = match lang.as_str() {
                "pt" => "pt",
                "es" => "es",
                "fr" => "fr",
                "de" => "de",
                "it" => "it",
                "pl" => "pl",
                "nl" => "nl",
                "tr" => "tr",
                "id" => "id",
                "ru" => "ru",
                _ => "en",
            };
            (static_lang, list.to_vec())
        }
        None => ("en", ENGLISH_PREFIXES.to_vec()),
    }
}

/// A prefix set of at most `budget` entries, localised when possible, always ending in "vs".
pub fn composite_prefixes(hl: &str, budget: usize) -> Vec<(&'static str, &'static str)> {
    let (lang, all) = question_prefixes(hl);
    if lang == "en" || budget == 0 {
        return ENGLISH_PREFIXES.iter().take(budget.max(1)).copied().collect();
    }
    let body: Vec<_> = all
        .iter()
        .filter(|(p, _)| *p != "vs")
        .take(budget.saturating_sub(1))
        .copied()
        .collect();
    let vs = all.last().copied().unwrap_or(("vs", "comparison"));
    let mut out = body;
    out.push(vs);
    out
}

pub fn unsupported_language_note(hl: &str) -> Option<String> {
    let lang = hl.split('-').next().unwrap_or("en").to_ascii_lowercase();
    if lang == "en" || local_prefixes(&lang).is_some() {
        return None;
    }
    Some(format!(
        "No localised question prefixes for hl={hl}; the English set was used, so expansions are English-biased. Pass a seed already phrased in the market's language. Localised sets: en, pt, es, fr, de, it, pl, nl, tr, id, ru."
    ))
}

fn local_prefix_angle(text: &str, lang: &str) -> Option<&'static str> {
    let list = local_prefixes(lang)?;
    let folded = fold(&normalize_query(text));
    let mut sorted = list.to_vec();
    sorted.sort_by_key(|b| std::cmp::Reverse(b.0.len()));
    for (prefix, angle) in sorted {
        let p = fold(&normalize_query(prefix));
        if p.is_empty() {
            continue;
        }
        if p.contains(' ') {
            if format!(" {folded} ").contains(&format!(" {p} ")) {
                return Some(angle);
            }
        } else if folded == p || folded.starts_with(&format!("{p} ")) {
            return Some(angle);
        }
    }
    None
}

/// Is this query question-shaped? Uses the market's language when available.
pub fn is_question(text: &str, hl: &str) -> bool {
    let lang = hl.split('-').next().unwrap_or("en").to_ascii_lowercase();
    let t = normalize_query(text);
    if t.is_empty() {
        return false;
    }
    if lang != "en"
        && let Some(list) = local_prefixes(&lang)
    {
        let non_vs: Vec<(&str, &str)> = list.iter().copied().filter(|(p, _)| *p != "vs").collect();
        let folded = fold(&t);
        for (prefix, _) in non_vs {
            let p = fold(&normalize_query(prefix));
            if folded == p || folded.starts_with(&format!("{p} ")) {
                return true;
            }
        }
        return false;
    }
    starts_any(
        &t,
        &[
            "how", "why", "what", "when", "where", "which", "who", "whom", "whose", "can", "could", "should",
            "would", "will", "is", "are", "was", "were", "does", "do", "did", "has", "have",
        ],
    )
}

/// Angle for a localised language or English fallback.
pub fn classify_angle_localized(text: &str, hl: &str) -> Option<&'static str> {
    let lang = hl.split('-').next().unwrap_or("en").to_ascii_lowercase();
    if lang != "en"
        && let Some(angle) = local_prefix_angle(text, &lang)
    {
        return Some(angle);
    }
    classify_angle(text)
}

static QUESTION_VERBS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "is are was were be been do does did can could should would will has have had need needs work works working worked use used using add adding added install installing installed create creating created make making made mean means meant matter matters help helps helped cost costs take takes took taken support supports supported run runs running exist exists existed generate generated write written check checked test tested validate validated read get got set configure configured enable enabled disable disabled build built fix fixed improve improved affect affects allow allowed require requires required replace replaces replaced compare compared go goes going gone went store stored stores put placed place located locate live lives find found look looks looking come comes came done host hosted serve served apply applies applied appear appears show shows shown update updated change changed load loaded point points see start started stop stopped end ends open opened save saved keep kept call called send sent handle handles parse parsed index indexed crawl crawled crawled fetch fetched cache cached ignore ignored block blocked follow follows followed respect respected clean cleaned cleaning descale descaling brew brewed brewing grind ground grinding steam steamed steaming froth frothing tamp tamped extract extracted extracting roast roasted roasting storing choose chose chosen pick picked buying buy learn learned understand avoid avoided prevent prevented cook cooked cooking bake baked freeze frozen reheat serve served pour poured mix mixed solve solved tune tuned adjust adjusted setup uninstall uninstalled upgrade upgraded migrate migrated debug debugged troubleshoot".split_whitespace().collect()
});

/// Realness score for a mined question: does it contain a verb, is it specific, and
/// did it appear under more than one prefix (a sign it is a genuine query)?
pub fn question_realness(question: &str, seed: &str, prefix_hits: usize) -> (f64, Vec<&'static str>) {
    let tokens = tokenize(question);
    let mut score = 0.0;
    let mut reasons = Vec::new();
    if tokens.iter().any(|t| QUESTION_VERBS.contains(t.as_str())) {
        score += 3.0;
        reasons.push("contains a verb");
    }
    let seed_tokens: HashSet<String> = content_tokens(seed).into_iter().collect();
    let extra = tokens
        .iter()
        .filter(|t| !seed_tokens.contains(*t) && !STOPWORDS.contains(t.as_str()))
        .count();
    if extra >= 2 {
        score += 1.5;
        reasons.push("specific: 2+ words beyond the seed");
    } else if extra == 1 {
        score += 0.5;
        reasons.push("some specificity");
    }
    if prefix_hits >= 2 {
        score += 2.0;
        reasons.push("appears under multiple prefixes");
    }
    if tokens.len() >= 4 {
        score += 0.5;
        reasons.push("long-tail");
    }
    (score, reasons)
}

/// Conservative spam / low-quality signals. Returns the reason when flagged.
pub fn suspect_reason(text: &str) -> Option<&'static str> {
    let t = format!(" {} ", fold(&normalize_query(text)));
    const SPAM: &[(&str, &str)] = &[
        (" casino ", "gambling spam"),
        (" betting ", "gambling spam"),
        (" escort ", "adult spam"),
        (" porn ", "adult spam"),
        (" xxx ", "adult spam"),
        (" sex video", "adult spam"),
        (" crack download", "piracy spam"),
        (" torrent ", "piracy spam"),
        (" mod apk", "piracy spam"),
        (" free download", "download spam"),
        (" whatsapp group", "group-link spam"),
        (" telegram group", "group-link spam"),
        (" vip ", "spam keyword"),
    ];
    for (needle, reason) in SPAM {
        if t.contains(needle) {
            return Some(reason);
        }
    }
    let digits = text.chars().filter(|c| c.is_ascii_digit()).count();
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    if digits >= 7 || (letters > 0 && digits > letters * 2) {
        return Some("mostly digits (phone number or ID spam)");
    }
    if text.chars().count() > 4 && text.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
        let letters = text.chars().filter(|c| c.is_alphabetic()).count();
        if letters >= 8 {
            return Some("all caps");
        }
    }
    None
}

/// Topical overlap between a candidate and its seed: 0.0 = shares content words,
/// 0.5 = partially related, 1.0 = no overlap at all.
pub fn off_topic_score(candidate: &str, seed: &str) -> f64 {
    let seed_tokens: HashSet<String> = content_tokens(seed).into_iter().collect();
    if seed_tokens.is_empty() {
        return 0.0;
    }
    let cand_tokens: HashSet<String> = content_tokens(candidate).into_iter().collect();
    let shared = seed_tokens.intersection(&cand_tokens).count();
    if shared == 0 {
        1.0
    } else if shared * 2 >= seed_tokens.len() {
        0.0
    } else {
        0.5
    }
}

/// Jaccard similarity on content tokens, used to merge near-duplicate candidates.
pub fn similarity(a: &str, b: &str) -> f64 {
    let a: HashSet<String> = content_tokens(a).into_iter().collect();
    let b: HashSet<String> = content_tokens(b).into_iter().collect();
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(&b).count() as f64;
    let union = a.union(&b).count() as f64;
    inter / union
}

/// A ready-to-use working title angle for a content candidate.
pub fn angle_hint(angle: Option<&str>) -> (&'static str, &'static str) {
    match angle {
        Some("how-to") => (
            "step-by-step tutorial with screenshots and a tested process",
            "steps + result + time/cost",
        ),
        Some("comparison") => (
            "head-to-head comparison with a clear winner and a table",
            "table + hands-on verdict",
        ),
        Some("listicle") => (
            "ranked list with a one-line reason per entry",
            "ranked picks + criteria",
        ),
        Some("definition") => (
            "plain-language definition, examples and why it matters",
            "cited definition + example",
        ),
        Some("verdict") => (
            "direct yes/no answer with the conditions that change it",
            "verdict + conditions",
        ),
        Some("news") => (
            "dated news explainer: what happened, why it matters, what's next",
            "dated primary sources",
        ),
        _ => (
            "practical explainer built around the search intent",
            "examples + sources",
        ),
    }
}

static POSITIVE_WORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "good great excellent amazing awesome love loved like liked best better helpful useful easy simple fast win wins winner successful success improve improved improvement benefit benefits recommend recommended favorite favourite perfect brilliant impressive exciting excited happy strong free new launch breakthrough innovative popular rising boost boost growth gain gains save saves saving worth top quality reliable".split_whitespace().collect()
});
static NEGATIVE_WORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "bad worst terrible awful hate hated dislike hard difficult slow broken fail fails failed failure problem problems issue issues bug bugs scam scammy dangerous risk risky warning recall lawsuit crash crashes crashed outage down decline declining falling drop dropped loss lose losing expensive overpriced disappointing disappointed useless waste avoid banned illegal vulnerable attack hack hacked leak leaked layoff layoffs".split_whitespace().collect()
});

/// Coarse lexicon tone for headlines / posts. Deliberately modest: it is a
/// conversation starter, not a trained sentiment model. Returns (label, score)
/// where score is in [-1, 1].
pub fn tone(text: &str) -> (&'static str, f64) {
    let tokens = tokenize(text);
    if tokens.is_empty() {
        return ("neutral", 0.0);
    }
    let mut pos = 0usize;
    let mut neg = 0usize;
    for t in &tokens {
        if POSITIVE_WORDS.contains(t.as_str()) {
            pos += 1;
        }
        if NEGATIVE_WORDS.contains(t.as_str()) {
            neg += 1;
        }
    }
    let total = pos + neg;
    if total == 0 {
        return ("neutral", 0.0);
    }
    let score = (pos as f64 - neg as f64) / total as f64;
    let label = if score >= 0.25 {
        "positive"
    } else if score <= -0.25 {
        "negative"
    } else {
        "mixed"
    };
    (label, score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_is_coarse_but_signed() {
        assert_eq!(tone("great helpful guide, love it").0, "positive");
        assert_eq!(tone("terrible broken scam, avoid").0, "negative");
        assert_eq!(tone("espresso machine").0, "neutral");
    }

    #[test]
    fn normalization_and_folding() {
        assert_eq!(
            normalize_query("  How to   Brew Espresso?! "),
            "how to brew espresso"
        );
        assert_eq!(fold("Cómo hacer café"), "como hacer cafe");
        assert_eq!(
            slugify("Best Espresso Machines (2026)"),
            "best-espresso-machines-2026"
        );
    }

    #[test]
    fn angles_cover_core_intents() {
        assert_eq!(
            classify_angle("how to descale an espresso machine"),
            Some("how-to")
        );
        assert_eq!(classify_angle("espresso vs pour over"), Some("comparison"));
        assert_eq!(classify_angle("what is crema in espresso"), Some("definition"));
        assert_eq!(
            classify_angle("is espresso stronger than coffee"),
            Some("verdict")
        );
        assert_eq!(classify_angle("best espresso beans 2026"), Some("listicle"));
        assert_eq!(classify_angle("when is the new iPhone released"), Some("news"));
        assert_eq!(classify_angle("espresso machine"), None);
        assert_eq!(
            classify_angle("how much espresso explained"),
            Some("how-to"),
            "a procedural prefix beats the word explained"
        );
        assert_eq!(
            classify_angle("espresso grind size explained"),
            Some("definition")
        );
    }

    #[test]
    fn localized_questions_and_angles() {
        assert!(is_question("como fazer cafe espresso", "pt-BR"));
        assert!(!is_question("melhor cafe espresso", "pt-BR"));
        assert_eq!(
            classify_angle_localized("como fazer cafe espresso", "pt-BR"),
            Some("how-to")
        );
        assert_eq!(
            classify_angle_localized("o que e espresso", "pt-BR"),
            Some("definition")
        );
        assert!(unsupported_language_note("ja-JP").is_some());
        assert!(unsupported_language_note("en-US").is_none());
    }

    #[test]
    fn question_realness_rewards_verbs_and_specificity() {
        let (weak, _) = question_realness("how to espresso", "espresso", 1);
        let (strong, reasons) = question_realness("how to descale an espresso machine", "espresso", 2);
        assert!(strong > weak);
        assert!(reasons.contains(&"appears under multiple prefixes"));
    }

    #[test]
    fn suspect_and_off_topic() {
        assert!(suspect_reason("free download crack espresso").is_some());
        assert!(suspect_reason("best espresso machine 2026").is_none());
        assert_eq!(
            off_topic_score("espresso machine for home", "espresso machine"),
            0.0
        );
        assert_eq!(
            off_topic_score("football scores tonight", "espresso machine"),
            1.0
        );
    }

    #[test]
    fn composite_budget_respected() {
        let p = composite_prefixes("pt-BR", 5);
        assert_eq!(p.len(), 5);
        assert_eq!(p.last().unwrap().0, "vs");
    }
}
