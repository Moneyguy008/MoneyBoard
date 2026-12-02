//! Online sounds from myinstants.com, shown in MoneyBoard's own UI.
//! Only fetches what you look at or click: a list page when you open a feed or
//! search, and one small MP3 when you play/preview/save it. Nothing bulk.

use crossbeam_channel::{unbounded, Receiver, Sender};
use std::io::Read;
use std::sync::Arc;

const SITE: &str = "https://www.myinstants.com";
const UA: &str = "MoneyBoard/0.1 (desktop soundboard)";
const MAX_SOUND_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub url: String,
    pub color: [u8; 3],
}

#[derive(Clone, PartialEq, Debug)]
pub enum Feed {
    Trending,
    Popular,
    Search(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Then {
    Play,
    Preview,
    Save,
}

pub type Loaded = (Arc<Vec<u8>>, Arc<Vec<f32>>);

pub enum Resp {
    List { feed: Feed, page: u32, res: Result<Vec<Item>, String> },
    Sound { url: String, then: Then, res: Result<Loaded, String> },
}

pub struct Online {
    tx: Sender<Resp>,
    pub rx: Receiver<Resp>,
    ctx: egui::Context,
}

impl Online {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = unbounded();
        Self { tx, rx, ctx }
    }

    pub fn fetch_list(&self, feed: Feed, page: u32) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let res = list(&feed, page);
            let _ = tx.send(Resp::List { feed, page, res });
            ctx.request_repaint();
        });
    }

    pub fn fetch_sound(&self, url: String, then: Then) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let res = sound(&url);
            let _ = tx.send(Resp::Sound { url, then, res });
            ctx.request_repaint();
        });
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().user_agent(UA).timeout(std::time::Duration::from_secs(15)).build()
}

fn list(feed: &Feed, page: u32) -> Result<Vec<Item>, String> {
    let url = match feed {
        Feed::Trending => format!("{SITE}/en/index/us/?page={page}"),
        Feed::Popular => format!("{SITE}/en/best_of_all_time/us/?page={page}"),
        Feed::Search(q) => format!("{SITE}/en/search/?name={}&page={page}", urlencode(q)),
    };
    let resp = agent().get(&url).call();
    let html = match resp {
        Ok(r) => r.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(404, _)) => return Ok(Vec::new()), // past the last page
        Err(e) => return Err(friendly(&e)),
    };
    Ok(parse(&html))
}

fn sound(url: &str) -> Result<Loaded, String> {
    let resp = agent().get(url).call().map_err(|e| friendly(&e))?;
    let mut bytes = Vec::new();
    resp.into_reader().take(MAX_SOUND_BYTES).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let ext = url.rsplit('.').next().unwrap_or("mp3").to_string();
    let pcm = crate::audio::decode_bytes(bytes.clone(), &ext).map_err(|e| format!("couldn't decode: {e}"))?;
    Ok((Arc::new(bytes), Arc::new(pcm)))
}

fn friendly(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, _) => format!("MyInstants said {code}"),
        ureq::Error::Transport(_) => "Can't reach MyInstants — are you online?".into(),
    }
}

/// Pull sound buttons out of a MyInstants list page.
pub fn parse(html: &str) -> Vec<Item> {
    let mut out = Vec::new();
    for chunk in html.split("<div class=\"instant\">").skip(1) {
        let Some(path) = between(chunk, "play('", "'") else { continue };
        let name = between(chunk, "class=\"instant-link", "</a>").and_then(|s| s.split_once('>').map(|(_, n)| n)).map(unescape).unwrap_or_default();
        let color = between(chunk, "background-color:#", ";").and_then(hex).unwrap_or([255, 0, 0]);
        let url = if path.starts_with("http") { path.to_string() } else { format!("{SITE}{path}") };
        let name = name.trim().to_string();
        if !name.is_empty() {
            out.push(Item { name, url, color });
        }
    }
    out
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> Option<&'a str> {
    let i = s.find(a)? + a.len();
    let j = s[i..].find(b)? + i;
    Some(&s[i..j])
}

fn hex(s: &str) -> Option<[u8; 3]> {
    let s = s.trim();
    if s.len() < 6 {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([p(0)?, p(2)?, p(4)?])
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").replace("&#x27;", "'").replace("&lt;", "<").replace("&gt;", ">")
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_buttons() {
        let html = r#"<div class="instant">
<div class="circle small-button-background" style="background-color:#FF0000;"></div>
<button class="small-button" onclick="play('/media/sounds/vine-boom.mp3', 'loader-81126', 'vine-boom-sound-70972')" title="Play VINE BOOM SOUND sound" type="button"></button>
<a href="/en/instant/vine-boom-sound-70972/" class="instant-link link-secondary">VINE BOOM &amp; more</a>
</div>"#;
        let v = super::parse(html);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].name, "VINE BOOM & more");
        assert_eq!(v[0].url, "https://www.myinstants.com/media/sounds/vine-boom.mp3");
        assert_eq!(v[0].color, [255, 0, 0]);
    }

    /// cargo test --release online_live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn online_live() {
        for f in [super::Feed::Trending, super::Feed::Popular, super::Feed::Search("bruh".into())] {
            let v = super::list(&f, 1).unwrap();
            println!("{f:?}: {} sounds, first: {:?}", v.len(), v.first().map(|i| &i.name));
            assert!(!v.is_empty());
        }
        let v = super::list(&super::Feed::Trending, 1).unwrap();
        let (bytes, pcm) = super::sound(&v[0].url).unwrap();
        println!("played '{}': {} KB download, {:.2}s audio", v[0].name, bytes.len() / 1024, pcm.len() as f32 / 48000.0);
        let p2 = super::list(&super::Feed::Trending, 2).unwrap();
        println!("trending page 2: {} sounds, first: {:?}", p2.len(), p2.first().map(|i| &i.name));
    }
}
