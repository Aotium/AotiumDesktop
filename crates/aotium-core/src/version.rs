//! Minecraft version ids, parsed in one place.
//!
//! Three features used to answer "is this version at least X" with their own
//! string handling: the Java requirement table, the AOT cache window and the
//! 26.x menu-fade agent. Each had a slightly different idea of what a version id
//! looks like, so a new scheme (26.1, 26.1.1, 26.1-pre2) had to be taught three
//! times.
//!
//! [`McVersion`] parses the release-style prefix (`1.21.11`, `26.4-snapshot-7`,
//! `1.21.9-pre9` → major/minor/patch) and orders it. Snapshots, alphas and
//! betas (`25w46a`, `b1.8.1`) do not parse, and most callers treat "not a
//! release-style id" as the oldest case. [`fabric_supports`] is the exception:
//! Fabric's window starts inside the weekly snapshots, so it reads that shape
//! too, and refuses everything else.

/// What kind of release a version is.
///
/// The profile spells these out as strings (`release`, `snapshot`, `old_beta`,
/// `old_alpha`); comparing those strings in four modules is how a typo becomes
/// "this version silently never matches the filter".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VersionKind {
    Release,
    Snapshot,
    OldBeta,
    OldAlpha,
    /// No `type` in the profile, or one this build does not know.
    #[default]
    Unknown,
}

impl VersionKind {
    /// The profile's own spelling, or [`VersionKind::Unknown`].
    pub fn parse(raw: &str) -> Self {
        match raw {
            "release" => Self::Release,
            "snapshot" => Self::Snapshot,
            "old_beta" => Self::OldBeta,
            "old_alpha" => Self::OldAlpha,
            _ => Self::Unknown,
        }
    }

    /// The spelling the profile uses, and what the UI shows.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Snapshot => "snapshot",
            Self::OldBeta => "old_beta",
            Self::OldAlpha => "old_alpha",
            Self::Unknown => "-",
        }
    }

    /// Beta and alpha builds: the ones no current loader supports.
    pub const fn is_old(self) -> bool {
        matches!(self, Self::OldBeta | Self::OldAlpha)
    }
}

/// A release-style Minecraft version: `major.minor[.patch]`.
///
/// The ordering is the numeric one, so `26.1 < 26.1.1` and `1.9 < 1.10`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct McVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl McVersion {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// `1.20.1` / `1.21.9-pre9` / `26.4-snapshot-7` → `1.20.1` / `1.21.9` /
    /// `26.4.0`.
    ///
    /// Anything after the third number (`-pre9`, `-snapshot-7`) is a qualifier
    /// on the same release and is ignored. A missing third number is `.0`.
    pub fn parse(id: &str) -> Option<Self> {
        let mut parts = id.split('.');
        let major: u32 = parts.next()?.parse().ok()?;
        let rest = parts.next()?;
        let minor: u32 = rest
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()?;
        // A third component is optional (`1.21`).
        let patch: u32 = parts
            .next()
            .and_then(|tail| {
                tail.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse()
                    .ok()
            })
            .or_else(|| rest.chars().any(|c| !c.is_ascii_digit()).then_some(0))
            .unwrap_or(0);
        Some(Self::new(major, minor, patch))
    }

    /// Whether this version is at least `major.minor.patch`.
    pub const fn at_least(self, major: u32, minor: u32, patch: u32) -> bool {
        self.major > major
            || (self.major == major && self.minor > minor)
            || (self.major == major && self.minor == minor && self.patch >= patch)
    }
}

/// Whether `installed` predates the pinned `offered` release.
///
/// Both dependency cards (aria2c, TinyRemapper) answer "update available?" by
/// comparing a version read off disk with a constant in their module. The rule
/// is one decision: dotted numbers, missing fields are zero, and anything
/// unreadable or with extra fields counts as current — a hand-built binary is
/// usable, just not something to nag about.
pub(crate) fn is_outdated(installed: &str, offered: &str) -> bool {
    match (parse_dotted(installed), parse_dotted(offered)) {
        (Some(installed), Some(offered)) => installed < offered,
        _ => false,
    }
}

/// `1.37.0` → `(1, 37, 0)`; missing fields are zero, junk is `None`.
fn parse_dotted(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    let patch = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// Whether Fabric Loader exists for this game version.
///
/// Fabric starts at 1.14. Neither the manifest's `type` nor mdt's loader check
/// can answer that on its own:
///
/// - `snapshot` covers `13w01a` and `25w46a` alike;
/// - `old_alpha` / `old_beta` cover ids such as `b1.8.1` and `rd-113211` that
///   are not release-style at all, and mdt treats every id it cannot parse as a
///   modern one (its weekly-snapshot allowance), so those were offered Fabric.
///
/// So the id decides, by its two shapes:
///
/// - release-style `major.minor[.patch]`, at least 1.14;
/// - weekly snapshot `YYwWWx`, at least `18w43b` — the first snapshot Fabric
///   lists (it has `18w43b` and `18w43c`; `18w43a` is not supported).
///
/// Anything else is refused. A naming scheme this build does not know is no
/// basis for an install, and an offer that must fail is worse than no offer.
pub fn fabric_supports(id: &str) -> bool {
    if let Some(version) = McVersion::parse(id) {
        return version >= McVersion::new(1, 14, 0);
    }
    weekly_snapshot(id).is_some_and(|snapshot| snapshot >= (18, 43, b'b'))
}

/// `18w43b` → `(18, 43, b'b')`; `None` for anything that is not `YYwWW` plus a
/// revision letter.
///
/// The letter has to be part of the comparison: Fabric lists `18w43b` but the
/// earlier `18w43a` does not run.
fn weekly_snapshot(id: &str) -> Option<(u32, u32, u8)> {
    let (year, rest) = id.split_once('w')?;
    if year.len() != 2 || !year.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let week = rest.get(..2)?;
    if !week.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let revision = *rest.as_bytes().get(2)?;
    if !revision.is_ascii_lowercase() {
        return None;
    }
    Some((year.parse().ok()?, week.parse().ok()?, revision))
}

impl std::fmt::Display for McVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_ids_parse_and_qualifiers_are_ignored() {
        assert_eq!(McVersion::parse("1.20.1"), Some(McVersion::new(1, 20, 1)));
        assert_eq!(McVersion::parse("1.21"), Some(McVersion::new(1, 21, 0)));
        assert_eq!(
            McVersion::parse("1.21.9-pre9"),
            Some(McVersion::new(1, 21, 9))
        );
        assert_eq!(
            McVersion::parse("26.4-snapshot-7"),
            Some(McVersion::new(26, 4, 0))
        );
        assert_eq!(McVersion::parse("26.1"), Some(McVersion::new(26, 1, 0)));
    }

    #[test]
    fn kinds_round_trip_through_their_labels() {
        for (raw, kind) in [
            ("release", VersionKind::Release),
            ("snapshot", VersionKind::Snapshot),
            ("old_beta", VersionKind::OldBeta),
            ("old_alpha", VersionKind::OldAlpha),
        ] {
            assert_eq!(VersionKind::parse(raw), kind);
            assert_eq!(kind.label(), raw);
        }
        assert_eq!(VersionKind::parse("nightly"), VersionKind::Unknown);
        assert_eq!(VersionKind::Unknown.label(), "-");
        assert!(VersionKind::OldBeta.is_old());
        assert!(!VersionKind::Release.is_old());
    }

    #[test]
    fn snapshots_and_legacy_ids_do_not_parse() {
        for id in ["25w46a", "b1.8.1", "a1.2.6", "", "v1.2", "1"] {
            assert_eq!(McVersion::parse(id), None, "{id}");
        }
    }

    #[test]
    fn dotted_dependency_versions_compare_numerically() {
        assert!(is_outdated("1.36.0", "1.37.0"));
        assert!(is_outdated("1.36", "1.37.0"));
        assert!(!is_outdated("1.37", "1.37.0"));
        assert!(!is_outdated("1.37.1", "1.37.0"));
        assert!(!is_outdated("1.37.0", "1.37.0"));
        // Unreadable and over-long versions count as current.
        assert!(!is_outdated("system", "1.37.0"));
        assert!(!is_outdated("1.37.0.1", "1.37.0"));
        assert!(!is_outdated("", "1.37.0"));
    }

    #[test]
    fn fabric_starts_at_1_14_and_ends_before_it_for_every_old_shape() {
        for id in [
            "1.14",
            "1.14.1",
            "1.20.1",
            "26.1",
            "1.14-pre1",
            "1.21.9-pre9",
        ] {
            assert!(fabric_supports(id), "{id}");
        }
        for id in [
            // Release-style, before Fabric existed.
            "1.13.2",
            "1.12.2",
            "1.8.9",
            "1.7.10",
            // Betas and alphas: unparseable, which mdt read as "modern".
            "b1.8.1",
            "b1.7.3",
            "a1.2.6",
            "rd-113211",
            "c0.30_01c",
            "inf-20100618",
            // Snapshots before 1.14, including the first 1.14 one Fabric does
            // not run.
            "13w01a",
            "17w50a",
            "18w30a",
            "18w43a",
            "",
            "unknown",
        ] {
            assert!(!fabric_supports(id), "{id}");
        }
        // 18w43b is Fabric's first supported snapshot; weekly ids after it
        // belong to the 1.14 window or later.
        for id in ["18w43b", "18w43c", "18w44a", "19w03a", "25w46a", "26w14a"] {
            assert!(fabric_supports(id), "{id}");
        }
    }

    #[test]
    fn ordering_is_numeric_not_lexical() {
        assert!(McVersion::parse("1.10").unwrap() > McVersion::parse("1.9").unwrap());
        assert!(McVersion::parse("26.1.1").unwrap() > McVersion::parse("26.1").unwrap());
        assert!(!McVersion::new(1, 9, 9).at_least(1, 9, 10));
        assert!(McVersion::new(26, 1, 0).at_least(26, 1, 0));
        assert!(!McVersion::new(26, 0, 5).at_least(26, 1, 0));
    }
}
