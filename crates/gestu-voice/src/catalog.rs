//! Pinned on-device Sherpa-ONNX neural voice catalog, speaker tables, and tuning controls.
//!
//! Mirrors the Android `SherpaVoiceCatalog`, `SherpaSpeakerTables`, and `SherpaTuning` definitions
//! 1:1 so voice IDs, speaker indices, and sampling defaults stay consistent across devices.

use crate::JENNY_LABEL;

/// Prefix used in `KEY_TTS_VOICE` to identify a catalog Sherpa-ONNX voice selection
/// (`"sherpa:<voice_id>#<speaker_index>"`). Legacy `"Jenny · Sherpa-ONNX"` also resolves cleanly.
pub const SHERPA_KEY_PREFIX: &str = "sherpa:";
pub const SPEAKER_SEPARATOR: char = '#';
pub const FREE_VOICE_ID: &str = "vits-piper-en_GB-jenny_dioco-medium";
pub const DEFAULT_VOICE_ID: &str = FREE_VOICE_ID;

/// Which sherpa-onnx model family a voice uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SherpaModelKind {
    /// Piper / LibriTTS-style VITS. Supports expressiveness (`noise_scale`) and rhythm (`noise_scale_w`).
    Vits,
    /// Kokoro multi-language. Expressiveness comes from its 54 distinct speakers.
    Kokoro,
    /// Matcha-TTS acoustic model + HiFiGAN/Vocos vocoder. Supports expressiveness (`noise_scale`).
    Matcha,
}

impl SherpaModelKind {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Vits => "VITS",
            Self::Kokoro => "Kokoro",
            Self::Matcha => "Matcha",
        }
    }
}

/// Separate vocoder paired with a Matcha acoustic model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VocoderSpec {
    pub url: &'static str,
    pub bytes: u64,
}

/// Per-voice sampling controls for Sherpa-ONNX neural voices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SherpaTuning {
    /// `noise_scale`: prosody / expressiveness variation (`0.0..=1.5`).
    pub noise_scale: f32,
    /// `noise_scale_w`: rhythm & phoneme-duration variation (`0.0..=1.5`, VITS only).
    pub noise_scale_w: f32,
    /// `silence_scale`: inter-clause & inter-sentence pause pacing (`0.2..=2.0`).
    pub silence_scale: f32,
}

impl SherpaTuning {
    pub const DEFAULT_NOISE_SCALE: f32 = 0.667;
    pub const DEFAULT_NOISE_SCALE_W: f32 = 0.8;
    pub const DEFAULT_SILENCE_SCALE: f32 = 0.85;
    pub const NOISE_MIN: f32 = 0.0;
    pub const NOISE_MAX: f32 = 1.5;
    pub const SILENCE_MIN: f32 = 0.2;
    pub const SILENCE_MAX: f32 = 2.0;

    pub const fn new(noise_scale: f32, noise_scale_w: f32) -> Self {
        Self {
            noise_scale,
            noise_scale_w,
            silence_scale: Self::DEFAULT_SILENCE_SCALE,
        }
    }

    pub fn clamped(self) -> Self {
        Self {
            noise_scale: if self.noise_scale.is_finite() {
                self.noise_scale.clamp(Self::NOISE_MIN, Self::NOISE_MAX)
            } else {
                Self::DEFAULT_NOISE_SCALE
            },
            noise_scale_w: if self.noise_scale_w.is_finite() {
                self.noise_scale_w.clamp(Self::NOISE_MIN, Self::NOISE_MAX)
            } else {
                Self::DEFAULT_NOISE_SCALE_W
            },
            silence_scale: if self.silence_scale.is_finite() {
                self.silence_scale
                    .clamp(Self::SILENCE_MIN, Self::SILENCE_MAX)
            } else {
                Self::DEFAULT_SILENCE_SCALE
            },
        }
    }

    /// Encodes as `"<noise_scale>,<noise_scale_w>,<silence_scale>"` (Android-compatible prefix).
    pub fn encoded(self) -> String {
        let c = self.clamped();
        format!(
            "{:.3},{:.3},{:.3}",
            c.noise_scale, c.noise_scale_w, c.silence_scale
        )
    }

    /// Parses `"<noise_scale>,<noise_scale_w>[,<silence_scale>]"`, falling back to `fallback`.
    pub fn parse(raw: Option<&str>, fallback: Self) -> Self {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return fallback.clamped();
        };
        let mut parts = raw.split(',');
        let noise_scale = parts
            .next()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(fallback.noise_scale);
        let noise_scale_w = parts
            .next()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(fallback.noise_scale_w);
        let silence_scale = parts
            .next()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(fallback.silence_scale);
        Self {
            noise_scale,
            noise_scale_w,
            silence_scale,
        }
        .clamped()
    }
}

impl Default for SherpaTuning {
    fn default() -> Self {
        Self::new(Self::DEFAULT_NOISE_SCALE, Self::DEFAULT_NOISE_SCALE_W)
    }
}

/// One pinned neural voice model in the Sherpa-ONNX catalog.
#[derive(Debug, Clone, Copy)]
pub struct SherpaVoice {
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub language_tag: &'static str,
    pub repo: &'static str,
    pub commit: &'static str,
    pub model_path: &'static str,
    pub tokens_path: &'static str,
    pub data_dir: Option<&'static str>,
    pub model_bytes: u64,
    pub speaker_names: &'static [&'static str],
    pub kind: SherpaModelKind,
    pub sample_rate: u32,
    pub default_tuning: SherpaTuning,
    pub extra_files: &'static [&'static str],
    pub lexicon_paths: &'static [&'static str],
    pub kokoro_lang: &'static str,
    pub speaker_languages: &'static [&'static str],
    pub vocoder: Option<VocoderSpec>,
}

impl SherpaVoice {
    pub const fn is_multi_speaker(&self) -> bool {
        self.speaker_names.len() > 1
    }

    pub const fn supports_noise_tuning(&self) -> bool {
        !matches!(self.kind, SherpaModelKind::Kokoro)
    }

    pub const fn supports_rhythm_tuning(&self) -> bool {
        matches!(self.kind, SherpaModelKind::Vits)
    }

    pub fn last_speaker_index(&self) -> usize {
        self.speaker_names.len().saturating_sub(1)
    }

    pub fn clamp_speaker(&self, speaker_index: usize) -> usize {
        speaker_index.min(self.last_speaker_index())
    }

    pub fn speaker_name(&self, speaker_index: usize) -> &'static str {
        self.speaker_names
            .get(self.clamp_speaker(speaker_index))
            .copied()
            .unwrap_or(self.display_name)
    }

    pub fn language_for_speaker(&self, speaker_index: usize) -> &'static str {
        self.speaker_languages
            .get(self.clamp_speaker(speaker_index))
            .copied()
            .filter(|s| !s.is_empty())
            .unwrap_or(self.kokoro_lang)
    }

    /// Total download bytes (model + vocoder if Matcha).
    pub const fn total_download_bytes(&self) -> u64 {
        match self.vocoder {
            Some(v) => self.model_bytes + v.bytes,
            None => self.model_bytes,
        }
    }

    /// Persisted voice key stored in `KEY_TTS_VOICE` (`"sherpa:<id>#<speaker>"`).
    pub fn storage_key(&self, speaker_index: usize) -> String {
        format!(
            "{SHERPA_KEY_PREFIX}{}{SPEAKER_SEPARATOR}{}",
            self.id,
            self.clamp_speaker(speaker_index)
        )
    }

    /// Bare selection key passed to the speech worker (`"<id>#<speaker>"`).
    pub fn selection_key(&self, speaker_index: usize) -> String {
        format!(
            "{}{SPEAKER_SEPARATOR}{}",
            self.id,
            self.clamp_speaker(speaker_index)
        )
    }
}

/// Resolved voice + clamped speaker index.
#[derive(Debug, Clone, Copy)]
pub struct SherpaSelection {
    pub voice: &'static SherpaVoice,
    pub speaker_index: usize,
}

impl SherpaSelection {
    pub fn storage_key(&self) -> String {
        self.voice.storage_key(self.speaker_index)
    }

    pub fn selection_key(&self) -> String {
        self.voice.selection_key(self.speaker_index)
    }

    pub fn short_label(&self) -> String {
        if self.voice.is_multi_speaker() {
            format!(
                "{} ({})",
                self.voice.display_name,
                self.voice.speaker_name(self.speaker_index)
            )
        } else {
            self.voice.display_name.to_string()
        }
    }

    pub fn full_label(&self) -> String {
        format!("{} · Sherpa-ONNX", self.short_label())
    }
}

// ============================================================================
// Speaker tables (exact 1:1 indices with Android `SherpaSpeakerTables.kt`)
// ============================================================================

pub static KOKORO_SPEAKERS: &[&str] = &[
    "af_alloy",
    "af_aoede",
    "af_bella",
    "af_heart",
    "af_jessica",
    "af_kore",
    "af_nicole",
    "af_nova",
    "af_river",
    "af_sarah",
    "af_sky",
    "am_adam",
    "am_echo",
    "am_eric",
    "am_fenrir",
    "am_liam",
    "am_michael",
    "am_onyx",
    "am_puck",
    "am_santa",
    "bf_alice",
    "bf_emma",
    "bf_isabella",
    "bf_lily",
    "bm_daniel",
    "bm_fable",
    "bm_george",
    "bm_lewis",
    "ef_dora",
    "em_alex",
    "ff_siwis",
    "hf_alpha",
    "hf_beta",
    "hm_omega",
    "hm_psi",
    "if_sara",
    "im_nicola",
    "jf_alpha",
    "jf_gongitsune",
    "jf_nezumi",
    "jf_tebukuro",
    "jm_kumo",
    "pf_dora",
    "pm_alex",
    "pm_santa",
    "zf_xiaobei",
    "zf_xiaoni",
    "zf_xiaoxiao",
    "zf_xiaoyi",
    "zm_yunjian",
    "zm_yunxi",
    "zm_yunxia",
    "zm_yunyang",
    "em_santa",
];

pub static KOKORO_LANGUAGES: &[&str] = &[
    "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us",
    "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us",
    "en-gb", "en-gb", "en-gb", "en-gb", "en-gb", "en-gb", "en-gb", "en-gb", "es", "es", "fr-fr",
    "hi", "hi", "hi", "hi", "it", "it", "ja", "ja", "ja", "ja", "ja", "pt-br", "pt-br", "pt-br",
    "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "en-us", "es",
];

pub static VCTK_SPEAKERS: &[&str] = &[
    "p239", "p236", "p264", "p250", "p259", "p247", "p261", "p263", "p283", "p286", "p274", "p276",
    "p270", "p281", "p277", "p231", "p271", "p238", "p257", "p273", "p284", "p329", "p361", "p287",
    "p360", "p374", "p376", "p310", "p304", "p334", "p340", "p323", "p347", "p330", "p308", "p314",
    "p317", "p339", "p311", "p294", "p305", "p266", "p335", "p318", "p351", "p333", "p313", "p316",
    "p244", "p307", "p363", "p336", "p297", "p312", "p267", "p275", "p295", "p258", "p288", "p301",
    "p232", "p292", "p272", "p280", "p278", "p341", "p268", "p298", "p299", "p279", "p285", "p326",
    "p300", "s5", "p230", "p345", "p254", "p269", "p293", "p252", "p262", "p243", "p227", "p343",
    "p255", "p229", "p240", "p248", "p253", "p233", "p228", "p282", "p251", "p246", "p234", "p226",
    "p260", "p245", "p241", "p303", "p265", "p306", "p237", "p249", "p256", "p302", "p364", "p225",
    "p362",
];

pub static L2ARCTIC_SPEAKERS: &[&str] = &[
    "TXHC", "THV", "SVBI", "ZHAA", "PNV", "TLV", "ERMS", "MBMPS", "HQTV", "TNI", "ASI", "HJK",
    "LXC", "NCC", "YKWK", "YDCK", "HKK", "NJS", "YBAA", "RRBI", "BWC", "ABA", "EBVS", "SKA",
];

pub static ARCTIC_SPEAKERS: &[&str] = &[
    "awb", "rms", "slt", "ksp", "clb", "lnh", "aew", "bdl", "jmk", "rxr", "fem", "ljm", "slp",
    "aup", "ahw", "axb", "eey", "gka",
];

pub static LIBRITTS_R_SPEAKERS: &[&str] = &[
    "3922", "8699", "4535", "6701", "3638", "922", "2531", "1638", "8848", "6544", "3615", "318",
    "6104", "5400", "5712", "1382", "2769", "2573", "1463", "6458", "4356", "3274", "8498", "5570",
    "176", "339", "28", "5909", "3869", "4899", "64", "3368", "3307", "5618", "3370", "4595",
    "7704", "8506", "8410", "6904", "5655", "2204", "501", "7314", "1027", "5054", "534", "2853",
    "5935", "2404", "7874", "816", "2053", "8066", "16", "4586", "1923", "2592", "1265", "6189",
    "100", "6371", "4957", "4116", "3003", "7739", "1752", "5717", "5012", "5062", "7481", "2299",
    "7188", "93", "4145", "8684", "7594", "2598", "3540", "7717", "6426", "4148", "1379", "2512",
    "335", "242", "8855", "8118", "369", "6575", "6694", "8080", "1283", "7434", "5290", "1731",
    "2401", "459", "192", "7910", "114", "5660", "1313", "203", "7460", "207", "6497", "6696",
    "7766", "6233", "3185", "2010", "2056", "3717", "5802", "5622", "2156", "4243", "5039", "4110",
    "1093", "1776", "7995", "6877", "5635", "54", "288", "4592", "7276", "688", "8388", "1422",
    "8152", "8194", "7000", "8527", "5126", "3923", "1054", "3927", "5029", "4098", "56", "7240",
    "5538", "1903", "6538", "3380", "6643", "7495", "8718", "8050", "1789", "126", "7245", "2517",
    "4438", "7145", "724", "4945", "9022", "6637", "6927", "6937", "8113", "5724", "6006", "3584",
    "2971", "2230", "7982", "1649", "3994", "7720", "6981", "781", "4973", "6206", "2481", "3157",
    "1509", "510", "7540", "8887", "7120", "2882", "7128", "8142", "7229", "2787", "8820", "2368",
    "4331", "4967", "4427", "6054", "3728", "274", "7134", "1603", "1383", "1165", "4363", "512",
    "5985", "7967", "2060", "7752", "7484", "8643", "3549", "5731", "7881", "667", "6828", "5740",
    "3483", "718", "6341", "1913", "3228", "7247", "7705", "1018", "8193", "6098", "3989", "7828",
    "5876", "7754", "4719", "8011", "7939", "5975", "2004", "6139", "8183", "3482", "3361", "4289",
    "231", "7789", "4598", "5239", "2638", "6300", "8474", "2194", "7832", "1079", "1335", "188",
    "1195", "5914", "1401", "7318", "5448", "1392", "3703", "2113", "7783", "8176", "6519", "7933",
    "7938", "7802", "6120", "224", "209", "5656", "3032", "6965", "258", "4837", "5489", "272",
    "3851", "7140", "2562", "1472", "79", "2775", "3046", "2532", "8266", "6099", "4425", "5293",
    "7981", "2045", "920", "511", "7416", "835", "1289", "8195", "7833", "8772", "968", "1641",
    "7117", "1678", "5809", "8028", "500", "6505", "7868", "14", "2238", "4744", "3733", "7515",
    "699", "5093", "6388", "7959", "98", "3914", "5246", "2570", "8396", "3513", "882", "7994",
    "5968", "8591", "806", "5261", "1271", "899", "3945", "8404", "249", "3008", "7139", "6395",
    "6215", "6080", "4054", "7825", "6683", "8725", "3230", "4138", "6160", "666", "6510", "3551",
    "8075", "225", "7169", "1851", "5984", "2960", "8329", "175", "6378", "480", "7538", "479",
    "5519", "8534", "4856", "101", "3521", "2256", "3083", "4278", "8713", "1226", "4222", "8494",
    "8776", "731", "6574", "5319", "8605", "5583", "6406", "4064", "4806", "3972", "7383", "5133",
    "597", "1025", "7313", "5304", "8758", "1050", "6499", "6956", "770", "4108", "2774", "3864",
    "4490", "4848", "1826", "6294", "7949", "1446", "7867", "8163", "953", "8138", "353", "7553",
    "8825", "5189", "2012", "948", "205", "1535", "8008", "1112", "7926", "4039", "716", "3967",
    "7932", "7525", "7316", "2393", "6788", "6550", "7011", "8791", "8119", "1777", "6014", "1046",
    "6269", "6188", "5266", "3490", "8786", "8824", "3448", "589", "576", "1121", "1806", "7294",
    "3119", "2688", "3446", "1012", "4807", "7498", "3905", "7384", "2992", "30", "497", "227",
    "4226", "5007", "1066", "8222", "7688", "6865", "6286", "8225", "3224", "8635", "1348", "3645",
    "1961", "8190", "6032", "7286", "5389", "3105", "1028", "6038", "764", "7437", "6555", "8875",
    "2074", "7809", "2240", "2827", "5386", "6763", "3009", "6339", "1825", "7569", "359", "7956",
    "2137", "8677", "4434", "329", "3289", "4290", "2999", "2427", "637", "2229", "1874", "9023",
    "3114", "6235", "4860", "4519", "561", "70", "4800", "2294", "6115", "2582", "8464", "5139",
    "6918", "337", "5810", "8401", "303", "5206", "2589", "7061", "2269", "2758", "3389", "4629",
    "707", "5606", "1513", "2473", "664", "5092", "5154", "6288", "6308", "4731", "3328", "7816",
    "3221", "8687", "7030", "476", "5918", "6317", "204", "8006", "6895", "1264", "112", "1859",
    "398", "1052", "3294", "1460", "8573", "5684", "8421", "5883", "7297", "246", "8057", "3835",
    "1748", "3816", "3357", "1053", "409", "868", "3118", "7520", "2494", "6686", "1241", "5190",
    "166", "4257", "1482", "5604", "1212", "2741", "1259", "984", "6492", "6167", "296", "6567",
    "6924", "2272", "7085", "2388", "1705", "1343", "7241", "451", "345", "5401", "6446", "612",
    "594", "7555", "7069", "2577", "5333", "8742", "6727", "1571", "4734", "7258", "3977", "373",
    "5723", "1365", "7285", "580", "836", "6782", "3654", "1974", "6258", "925", "949", "2790",
    "698", "6373", "2785", "1222", "2751", "3825", "5115", "1827", "3171", "119", "850", "3258",
    "7909", "1322", "8097", "22", "7478", "1349", "4854", "2929", "7335", "5868", "454", "7945",
    "2654", "3493", "1060", "8545", "6509", "5002", "7732", "3082", "1779", "2709", "7398", "8879",
    "639", "598", "5672", "6553", "4111", "1417", "7991", "380", "8459", "8347", "1769", "2673",
    "3330", "7051", "1337", "4057", "4839", "6060", "7095", "278", "1445", "6518", "2364", "1958",
    "548", "4010", "3072", "6993", "8575", "2149", "240", "2920", "5588", "1885", "6082", "9026",
    "340", "159", "7730", "7962", "1987", "3876", "8771", "5123", "3866", "3546", "7777", "115",
    "5337", "475", "1724", "6359", "4260", "2110", "1845", "4335", "4133", "783", "8479", "1448",
    "1160", "7647", "2618", "3630", "4013", "5242", "7957", "3852", "3889", "1387", "439", "1425",
    "2061", "7395", "7837", "5147", "2319", "3781", "1311", "4733", "8705", "3094", "2823", "1914",
    "954", "4381", "4044", "593", "8300", "7558", "6494", "6330", "5940", "7126", "1061", "6352",
    "5186", "1944", "2285", "6673", "5746", "208", "492", "216", "979", "1668", "6620", "711",
    "7733", "8619", "5157", "829", "3180", "3979", "1556", "3379", "5727", "596", "2127", "581",
    "2652", "2628", "1849", "4238", "606", "1224", "1629", "1413", "957", "8592", "2254", "1323",
    "122", "2093", "1100", "81", "323", "815", "2581", "543", "6037", "2397", "5513", "4495",
    "5776", "17", "4590", "8228", "708", "3792", "3790", "7090", "1943", "4246", "559", "3738",
    "2167", "1933", "2162", "549", "3025", "1182", "4358", "636", "986", "8490", "3340", "90",
    "1487", "1639", "1547", "4152", "1498", "1740", "6157", "217", "2201", "362", "2146", "1801",
    "5063", "7339", "663", "38", "1336", "3215", "210", "6075", "55", "2411", "7445", "5767",
    "2812", "472", "803", "4236", "7665", "1607", "1316", "7475", "3001", "1473", "3537", "3070",
    "1390", "1290", "2499", "154", "7518", "408", "1811", "1734", "7342", "8722", "1754", "7657",
    "583", "830", "6690", "1552", "2498", "1296", "3686", "157", "487", "6119", "4926", "4846",
    "1536", "2674", "1645", "3187", "1058", "2039", "4071", "4433", "1175", "434", "1001", "2816",
    "820", "2696", "4681", "2085",
];

// ============================================================================
// Pinned Voice Catalog (Jenny first, Kokoro second, then remaining 16 voices)
// ============================================================================

pub static VOICES: &[SherpaVoice] = &[
    // 1. Jenny (default / free voice bundled with English recognition pack)
    SherpaVoice {
        id: "vits-piper-en_GB-jenny_dioco-medium",
        display_name: "Jenny",
        description: "British English, female, received pronunciation",
        language_tag: "en-GB",
        repo: "csukuangfj/vits-piper-en_GB-jenny_dioco-medium",
        commit: "00bac9d2e32e93b1e60237d26b85971bba95092d",
        model_path: "en_GB-jenny_dioco-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_202_351,
        speaker_names: &["Jenny"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 2. Kokoro (most natural multi-language neural voice, 54 speakers)
    SherpaVoice {
        id: "kokoro-multi-lang-v1_0",
        display_name: "Kokoro",
        description: "54 voices, 8 languages, most natural",
        language_tag: "en-US",
        repo: "csukuangfj/kokoro-multi-lang-v1_0",
        commit: "f7b96bb6bef5c5da4d3aa4f4e0498fbbf62dc78b",
        model_path: "model.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 353_762_203,
        speaker_names: KOKORO_SPEAKERS,
        kind: SherpaModelKind::Kokoro,
        sample_rate: 24_000,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &["voices.bin"],
        lexicon_paths: &[],
        kokoro_lang: "en-us",
        speaker_languages: KOKORO_LANGUAGES,
        vocoder: None,
    },
    // 3. Lessac (US female, standard)
    SherpaVoice {
        id: "vits-piper-en_US-lessac-medium",
        display_name: "Lessac",
        description: "US English, female, natural pace",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-lessac-medium",
        commit: "83f7470750b36549037551ef7007fa3b4b8697e0",
        model_path: "en_US-lessac-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_201_425,
        speaker_names: &["Lessac"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 4. Ryan (US male, standard)
    SherpaVoice {
        id: "vits-piper-en_US-ryan-medium",
        display_name: "Ryan",
        description: "US English, male, natural pace",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-ryan-medium",
        commit: "2784cf0f7510312ed567a5d227bcbec28dcd661e",
        model_path: "en_US-ryan-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_201_425,
        speaker_names: &["Ryan"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 5. Amy (US female, lightweight)
    SherpaVoice {
        id: "vits-piper-en_US-amy-low",
        display_name: "Amy",
        description: "US English, female, lighter model",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-amy-low",
        commit: "76da6ca287517a49f58b943c4c4fdb0c1e94d61f",
        model_path: "en_US-amy-low.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_104_657,
        speaker_names: &["Amy"],
        kind: SherpaModelKind::Vits,
        sample_rate: 16_000,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 6. Alba (British / Scottish female)
    SherpaVoice {
        id: "vits-piper-en_GB-alba-medium",
        display_name: "Alba",
        description: "British English, female, Scottish accent",
        language_tag: "en-GB",
        repo: "csukuangfj/vits-piper-en_GB-alba-medium",
        commit: "7e469a54c7a4f5bd191cae788e197266e2c9c5ac",
        model_path: "en_GB-alba-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_201_430,
        speaker_names: &["Alba"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 7. Lessac High (US female, high fidelity)
    SherpaVoice {
        id: "vits-piper-en_US-lessac-high",
        display_name: "Lessac High",
        description: "US English, female, high fidelity",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-lessac-high",
        commit: "a3cffbe82b4df3b9edefa73189f4443ed638d9a1",
        model_path: "en_US-lessac-high.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 113_896_253,
        speaker_names: &["Lessac"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 8. Ryan High (US male, high fidelity)
    SherpaVoice {
        id: "vits-piper-en_US-ryan-high",
        display_name: "Ryan High",
        description: "US English, male, high fidelity",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-ryan-high",
        commit: "8454dfc37b2e296399b4429eef62f9c74230309c",
        model_path: "en_US-ryan-high.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 120_787_686,
        speaker_names: &["Ryan"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 9. Cori High (British female, high fidelity)
    SherpaVoice {
        id: "vits-piper-en_GB-cori-high",
        display_name: "Cori High",
        description: "British English, female, high fidelity",
        language_tag: "en-GB",
        repo: "csukuangfj/vits-piper-en_GB-cori-high",
        commit: "37f6efb503f5dc22de01bad04c9a118a99111096",
        model_path: "en_GB-cori-high.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 114_220_420,
        speaker_names: &["Cori"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 10. LJ Speech High (US female, audiobook)
    SherpaVoice {
        id: "vits-piper-en_US-ljspeech-high",
        display_name: "LJ Speech High",
        description: "US English, female, audiobook narration",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-ljspeech-high",
        commit: "6356d891ee71f4bed94a2b44ec29c010c39c0733",
        model_path: "en_US-ljspeech-high.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 114_200_079,
        speaker_names: &["LJSpeech"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 11. HFC Female (US broadcast)
    SherpaVoice {
        id: "vits-piper-en_US-hfc_female-medium",
        display_name: "HFC Female",
        description: "US English, female, crisp broadcast tone",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-hfc_female-medium",
        commit: "127829225a73a7f87cb0f07be5aef40895b87abd",
        model_path: "en_US-hfc_female-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_202_379,
        speaker_names: &["HFC Female"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 12. Bryce (US male, warm conversational)
    SherpaVoice {
        id: "vits-piper-en_US-bryce-medium",
        display_name: "Bryce",
        description: "US English, male, warm conversational tone",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-bryce-medium",
        commit: "b7f24892d9291522cf27e7cbfe34f17fa1cf4b17",
        model_path: "en_US-bryce-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_532_447,
        speaker_names: &["Bryce"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 13. Kristin (US female, warm conversational)
    SherpaVoice {
        id: "vits-piper-en_US-kristin-medium",
        display_name: "Kristin",
        description: "US English, female, warm conversational tone",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-kristin-medium",
        commit: "6fdc68249ba2b1b41c1c42ec74341d1599e2c96e",
        model_path: "en_US-kristin-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 63_532_447,
        speaker_names: &["Kristin"],
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 14. LibriTTS-R (904 US English audiobook speakers)
    SherpaVoice {
        id: "vits-piper-en_US-libritts_r-medium",
        display_name: "LibriTTS-R",
        description: "US English, 904 speakers, audiobook voices",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-libritts_r-medium",
        commit: "fe872db7e697e9f2a45d09328953f1fd2a9df630",
        model_path: "en_US-libritts_r-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 78_582_001,
        speaker_names: LIBRITTS_R_SPEAKERS,
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(0.333, 0.333),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 15. VCTK (109 British English speakers)
    SherpaVoice {
        id: "vits-piper-en_GB-vctk-medium",
        display_name: "VCTK",
        description: "British English, 109 speakers, varied accents",
        language_tag: "en-GB",
        repo: "csukuangfj/vits-piper-en_GB-vctk-medium",
        commit: "808fe9a67d183147d0fdae38fdde60018660d138",
        model_path: "en_GB-vctk-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 76_953_812,
        speaker_names: VCTK_SPEAKERS,
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(0.333, 0.333),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 16. L2-ARCTIC (24 non-native English accent speakers)
    SherpaVoice {
        id: "vits-piper-en_US-l2arctic-medium",
        display_name: "L2-ARCTIC",
        description: "English, 24 speakers, non-native accents",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-l2arctic-medium",
        commit: "52aad8378f31a0b9bbfa1980aefdc6c0295b3433",
        model_path: "en_US-l2arctic-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 76_779_726,
        speaker_names: L2ARCTIC_SPEAKERS,
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 17. ARCTIC (18 studio US English speakers)
    SherpaVoice {
        id: "vits-piper-en_US-arctic-medium",
        display_name: "ARCTIC",
        description: "US English, 18 clear studio speakers",
        language_tag: "en-US",
        repo: "csukuangfj/vits-piper-en_US-arctic-medium",
        commit: "ac25cd91991e9ef8529d6fc40fa45cee314d596d",
        model_path: "en_US-arctic-medium.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 76_767_438,
        speaker_names: ARCTIC_SPEAKERS,
        kind: SherpaModelKind::Vits,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(
            SherpaTuning::DEFAULT_NOISE_SCALE,
            SherpaTuning::DEFAULT_NOISE_SCALE_W,
        ),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: None,
    },
    // 18. Matcha LJSpeech (fast acoustic model + Vocos 22 kHz vocoder)
    SherpaVoice {
        id: "matcha-icefall-en_US-ljspeech",
        display_name: "Matcha LJSpeech",
        description: "US English, female, fast and crisp",
        language_tag: "en-US",
        repo: "csukuangfj/matcha-icefall-en_US-ljspeech",
        commit: "90fa58fa7e779f686fe43d21472e8e3df28d3fc8",
        model_path: "model-steps-3.onnx",
        tokens_path: "tokens.txt",
        data_dir: Some("espeak-ng-data"),
        model_bytes: 74_158_211,
        speaker_names: &["LJSpeech"],
        kind: SherpaModelKind::Matcha,
        sample_rate: 22_050,
        default_tuning: SherpaTuning::new(1.0, SherpaTuning::DEFAULT_NOISE_SCALE_W),
        extra_files: &[],
        lexicon_paths: &[],
        kokoro_lang: "",
        speaker_languages: &[],
        vocoder: Some(VocoderSpec {
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/vocoder-models/vocos-22khz-univ.onnx",
            bytes: 53_884_024,
        }),
    },
];

pub fn by_id(id: &str) -> Option<&'static SherpaVoice> {
    VOICES.iter().find(|v| v.id == id)
}

pub fn default_voice() -> &'static SherpaVoice {
    &VOICES[0]
}

/// Returns `Some(SherpaSelection)` if `stored` represents a Sherpa-ONNX neural voice
/// (either legacy `"Jenny · Sherpa-ONNX"`, `"sherpa:<id>#<sid>"`, or bare `"<id>#<sid>"`),
/// or `None` if it is a Windows SAPI voice name or empty string.
pub fn parse_selection(stored: &str) -> Option<SherpaSelection> {
    let trimmed = stored.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == JENNY_LABEL {
        return Some(SherpaSelection {
            voice: default_voice(),
            speaker_index: 0,
        });
    }
    let body = trimmed.strip_prefix(SHERPA_KEY_PREFIX).unwrap_or(trimmed);
    let (id, sid_str) = match body.split_once(SPEAKER_SEPARATOR) {
        Some((id, sid)) => (id, Some(sid)),
        None => (body, None),
    };
    let voice = by_id(id)?;
    let raw_sid = sid_str.and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    Some(SherpaSelection {
        voice,
        speaker_index: voice.clamp_speaker(raw_sid),
    })
}

/// Always resolves to a real catalog voice, falling back to Jenny (speaker 0).
pub fn resolve_selection(stored: &str) -> SherpaSelection {
    parse_selection(stored).unwrap_or(SherpaSelection {
        voice: default_voice(),
        speaker_index: 0,
    })
}

pub fn is_sherpa_voice_key(stored: &str) -> bool {
    parse_selection(stored).is_some()
}

pub fn format_bytes_mb(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 100.0 {
        format!("{:.0} MB", mb)
    } else {
        format!("{:.0} MB", mb.max(1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_matches_android_order_and_speaker_tables() {
        assert_eq!(VOICES.len(), 18);
        assert_eq!(VOICES[0].id, FREE_VOICE_ID);
        assert_eq!(VOICES[1].id, "kokoro-multi-lang-v1_0");
        assert_eq!(KOKORO_SPEAKERS.len(), 54);
        assert_eq!(KOKORO_LANGUAGES.len(), 54);
        assert_eq!(VCTK_SPEAKERS.len(), 109);
        assert_eq!(L2ARCTIC_SPEAKERS.len(), 24);
        assert_eq!(ARCTIC_SPEAKERS.len(), 18);
        assert_eq!(LIBRITTS_R_SPEAKERS.len(), 904);
    }

    #[test]
    fn selection_keys_round_trip_and_support_legacy_jenny_label() {
        let jenny = parse_selection(JENNY_LABEL).expect("legacy Jenny label");
        assert_eq!(jenny.voice.id, FREE_VOICE_ID);
        assert_eq!(jenny.speaker_index, 0);

        let kokoro = by_id("kokoro-multi-lang-v1_0").unwrap();
        let stored = kokoro.storage_key(21); // bf_emma (en-gb)
        assert_eq!(stored, "sherpa:kokoro-multi-lang-v1_0#21");
        let parsed = parse_selection(&stored).expect("kokoro key");
        assert_eq!(parsed.voice.id, "kokoro-multi-lang-v1_0");
        assert_eq!(parsed.speaker_index, 21);
        assert_eq!(parsed.voice.speaker_name(21), "bf_emma");
        assert_eq!(parsed.voice.language_for_speaker(21), "en-gb");

        // Clamping out-of-range speaker index
        let clamped = parse_selection("sherpa:kokoro-multi-lang-v1_0#999").unwrap();
        assert_eq!(clamped.speaker_index, 53);

        // Windows SAPI voice name is not a Sherpa key
        assert!(parse_selection("Microsoft Zira Desktop").is_none());
        assert!(parse_selection("").is_none());
    }

    #[test]
    fn tuning_encode_parse_clamps_and_handles_two_or_three_components() {
        let def = SherpaTuning::default();
        let parsed_two = SherpaTuning::parse(Some("0.333,0.45"), def);
        assert!((parsed_two.noise_scale - 0.333).abs() < 1e-4);
        assert!((parsed_two.noise_scale_w - 0.45).abs() < 1e-4);
        assert!((parsed_two.silence_scale - SherpaTuning::DEFAULT_SILENCE_SCALE).abs() < 1e-4);

        let encoded = SherpaTuning {
            noise_scale: 1.25,
            noise_scale_w: 0.9,
            silence_scale: 1.15,
        }
        .encoded();
        let rt = SherpaTuning::parse(Some(&encoded), def);
        assert!((rt.noise_scale - 1.25).abs() < 1e-3);
        assert!((rt.noise_scale_w - 0.9).abs() < 1e-3);
        assert!((rt.silence_scale - 1.15).abs() < 1e-3);

        let clamped = SherpaTuning::parse(Some("-5.0,99.0,0.01"), def);
        assert_eq!(clamped.noise_scale, SherpaTuning::NOISE_MIN);
        assert_eq!(clamped.noise_scale_w, SherpaTuning::NOISE_MAX);
        assert_eq!(clamped.silence_scale, SherpaTuning::SILENCE_MIN);
    }
}
