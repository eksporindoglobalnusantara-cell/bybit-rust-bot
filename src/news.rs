//! News/sentiment GATE, bukan sinyal trading.
//! RSS publik tanpa key + klasifikasi kata kunci yang kasar dan bisa salah.
//! Fungsinya hanya rem: berita sangat negatif memblokir LONG baru dan
//! mengecilkan ukuran. Berita positif TIDAK pernah memicu beli.

use serde::Serialize;

const FEEDS: [(&str, &str); 2] = [
    ("CoinDesk", "https://www.coindesk.com/arc/outboundfeeds/rss/"),
    ("Cointelegraph", "https://cointelegraph.com/rss"),
];

// Kata yang biasanya menandai kejadian buruk pasar. Sengaja sempit supaya
// headline netral tidak ikut terhitung.
const SEVERE: [&str; 12] = [
    "hack", "exploit", "bankrupt", "collapse", "crash", "liquidation",
    "banned", "fraud", "stolen", "insolvent", "halt", "depeg",
];
const NEGATIVE: [&str; 12] = [
    "lawsuit", "sued", "investigation", "crackdown", "plunge", "sell-off",
    "selloff", "outflow", "warning", "risk", "decline", "bearish",
];
const POSITIVE: [&str; 8] = [
    "approved", "approval", "inflow", "record high", "rally", "adoption",
    "partnership", "upgrade",
];

#[derive(Debug, Clone, Serialize)]
pub struct Headline {
    pub title: String,
    pub source: String,
    pub link: String,
    pub sentiment: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewsGate {
    pub available: bool,
    pub message: String,
    /// normal | caution | severe | unknown
    pub risk_level: String,
    pub score: i32,
    pub gate_note: String,
    pub fetched_at: String,
    pub headlines: Vec<Headline>,
}

impl NewsGate {
    pub fn unknown(msg: &str) -> Self {
        Self {
            available: false,
            message: msg.to_string(),
            risk_level: "unknown".into(),
            score: 0,
            gate_note: "Berita tidak tersedia: ukuran posisi dikecilkan setengah, sinyal teknikal tetap yang menentukan.".into(),
            fetched_at: chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string(),
            headlines: vec![],
        }
    }

    /// (boleh_long, faktor_ukuran). Berita tidak pernah MEMBUAT entry.
    pub fn entry_policy(&self) -> (bool, f64) {
        match self.risk_level.as_str() {
            "severe" => (false, 0.5),
            "caution" | "unknown" => (true, 0.5),
            _ => (true, 1.0),
        }
    }
}

fn classify(title: &str) -> (i32, &'static str) {
    let t = title.to_lowercase();
    let mut score = 0;
    for w in SEVERE {
        if t.contains(w) {
            score -= 3;
        }
    }
    for w in NEGATIVE {
        if t.contains(w) {
            score -= 1;
        }
    }
    for w in POSITIVE {
        if t.contains(w) {
            score += 1;
        }
    }
    let label = if score < 0 {
        "negatif"
    } else if score > 0 {
        "positif"
    } else {
        "netral"
    };
    (score, label)
}

fn unescape(s: &str) -> String {
    s.replace("<![CDATA[", "")
        .replace("]]>", "")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .trim()
        .to_string()
}

fn tag(block: &str, name: &str) -> String {
    let open = format!("<{}", name);
    if let Some(i) = block.find(&open) {
        if let Some(j) = block[i..].find('>') {
            let rest = &block[i + j + 1..];
            let close = format!("</{}>", name);
            if let Some(k) = rest.find(&close) {
                return unescape(&rest[..k]);
            }
        }
    }
    String::new()
}

pub fn parse_rss(xml: &str, source: &str, max: usize) -> Vec<Headline> {
    xml.split("<item")
        .skip(1)
        .filter_map(|block| {
            let title = tag(block, "title");
            if title.is_empty() {
                return None;
            }
            let (_, sentiment) = classify(&title);
            Some(Headline {
                title,
                source: source.to_string(),
                link: tag(block, "link"),
                sentiment: sentiment.to_string(),
            })
        })
        .take(max)
        .collect()
}

pub fn gate_from_headlines(headlines: Vec<Headline>) -> NewsGate {
    // Hanya 12 headline teratas yang dinilai supaya berita lama tidak menahan bot.
    let score: i32 = headlines
        .iter()
        .take(12)
        .map(|h| classify(&h.title).0)
        .sum();
    let (risk_level, gate_note) = if score <= -6 {
        ("severe", "Berita sangat negatif: LONG baru diblokir, ukuran posisi lain setengah.")
    } else if score <= -3 {
        ("caution", "Berita cenderung negatif: ukuran posisi baru setengah.")
    } else {
        ("normal", "Tidak ada rem berita. Entry tetap hanya dari sinyal teknikal candle tertutup.")
    };
    NewsGate {
        available: true,
        message: "RSS publik CoinDesk/Cointelegraph, klasifikasi kata kunci kasar.".into(),
        risk_level: risk_level.into(),
        score,
        gate_note: gate_note.into(),
        fetched_at: chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string(),
        headlines,
    }
}

pub async fn fetch_news(http: &reqwest::Client) -> NewsGate {
    let mut all = Vec::new();
    let mut errors = Vec::new();
    for (source, url) in FEEDS {
        match http
            .get(url)
            .header("User-Agent", "bybit-rust-bot/0.2 news-gate")
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => match r.text().await {
                Ok(xml) => all.extend(parse_rss(&xml, source, 8)),
                Err(e) => errors.push(format!("{}: {}", source, e)),
            },
            Ok(r) => errors.push(format!("{}: HTTP {}", source, r.status())),
            Err(e) => errors.push(format!("{}: {}", source, e)),
        }
    }
    if all.is_empty() {
        return NewsGate::unknown(&format!(
            "Sumber berita tidak tersedia ({}). Tidak ada headline yang dikarang.",
            errors.join("; ")
        ));
    }
    gate_from_headlines(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn h(t: &str) -> Headline {
        Headline { title: t.into(), source: "x".into(), link: String::new(), sentiment: classify(t).1.into() }
    }
    #[test]
    fn severe_news_blocks_longs_only() {
        let g = gate_from_headlines(vec![
            h("Exchange hack: funds stolen in exploit"),
            h("Bitcoin crash triggers liquidation wave"),
        ]);
        assert_eq!(g.risk_level, "severe");
        assert_eq!(g.entry_policy(), (false, 0.5));
    }
    #[test]
    fn good_news_never_upsizes() {
        let g = gate_from_headlines(vec![h("ETF approved, record high rally")]);
        assert_eq!(g.entry_policy(), (true, 1.0));
    }
    #[test]
    fn parses_rss_titles() {
        let xml = "<rss><channel><item><title><![CDATA[BTC &amp; ETH]]></title><link>https://x/1</link></item></channel></rss>";
        let v = parse_rss(xml, "S", 5);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].title, "BTC & ETH");
    }
}
