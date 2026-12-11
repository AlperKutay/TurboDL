//! Fragment plans: the list of pieces a stream track is made of (TS `engine/fragments.ts`).

/// AES-128-CBC key of a fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentKey {
    pub url: String,
    /// `None`: the IV is the fragment's media sequence number.
    pub iv: Option<[u8; 16]>,
}

/// Inclusive byte range inside a fragment's URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    pub url: String,
    pub range: Option<ByteRange>,
    /// Absent for clear fragments.
    pub key: Option<FragmentKey>,
    /// Media sequence number (HLS).
    pub sequence: u64,
}

impl Fragment {
    pub fn new(url: String, sequence: u64) -> Self {
        Self {
            url,
            range: None,
            key: None,
            sequence,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FragmentPlan {
    pub init: Option<Fragment>,
    pub fragments: Vec<Fragment>,
}
