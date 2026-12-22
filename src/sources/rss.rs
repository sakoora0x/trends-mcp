//! RSS / Atom / XML parsing for Google News, Google Trends realtime feeds and arXiv.
//! Uses local tag names so namespace prefixes (`ht:`, `media:`, `arxiv:`) do not matter.

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NewsArticle {
    pub title: String,
    pub publisher: Option<String>,
    pub url: Option<String>,
    pub published: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendArticle {
    pub title: Option<String>,
    pub url: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendingItem {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub link: Option<String>,
    pub published: Option<String>,
    pub approx_traffic: Option<u64>,
    pub traffic_label: Option<String>,
    pub picture: Option<String>,
    pub articles: Vec<TrendArticle>,
}

fn decode_text(e: &quick_xml::events::BytesText<'_>) -> String {
    let raw = e
        .decode()
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| String::from_utf8_lossy(e.as_ref()).into_owned());
    quick_xml::escape::unescape(&raw)
        .map(|c| c.into_owned())
        .unwrap_or(raw)
}

fn local_name(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let local = s.rsplit(':').next().unwrap_or(&s);
    local.to_ascii_lowercase()
}

pub fn parse_rfc2822_to_iso(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let parsed = chrono::DateTime::parse_from_rfc2822(raw).ok().or_else(|| {
        // Be tolerant of feeds whose weekday does not match the date, and of "GMT".
        let without_weekday = raw.split_once(',').map(|(_, rest)| rest.trim()).unwrap_or(raw);
        let normalised = without_weekday
            .replace(" GMT", " +0000")
            .replace(" UTC", " +0000");
        chrono::DateTime::parse_from_str(&normalised, "%d %b %Y %H:%M:%S %z").ok()
    });
    parsed.map(|dt| {
        dt.with_timezone(&chrono::Utc)
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    })
}

/// Parse Google News RSS. Titles arrive as "Headline - Publisher"; the suffix is
/// stripped when it matches `<source>`. Sorted newest first.
pub fn parse_google_news_rss(xml: &str) -> Result<Vec<NewsArticle>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_item = false;
    let mut active: Option<String> = None;
    let mut text_buf = String::new();
    let mut cur = NewsArticle {
        title: String::new(),
        publisher: None,
        url: None,
        published: None,
    };
    let mut raw_title = String::new();
    let mut raw_source = String::new();
    let mut out: Vec<NewsArticle> = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "item" {
                    in_item = true;
                    raw_title.clear();
                    raw_source.clear();
                    cur = NewsArticle {
                        title: String::new(),
                        publisher: None,
                        url: None,
                        published: None,
                    };
                    active = None;
                } else if in_item {
                    active = Some(name);
                    text_buf.clear();
                }
            }
            Ok(Event::Text(e)) => {
                if active.is_some() {
                    let t = decode_text(&e);
                    text_buf.push_str(&t);
                }
            }
            Ok(Event::CData(e)) => {
                if active.is_some() {
                    text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "item" {
                    in_item = false;
                    let title = raw_title.trim().to_string();
                    if !title.is_empty() {
                        let publisher = raw_source.trim().to_string();
                        let clean = if !publisher.is_empty() && title.ends_with(&format!(" - {publisher}")) {
                            title[..title.len() - publisher.len() - 3].trim().to_string()
                        } else {
                            title.clone()
                        };
                        cur.title = clean;
                        cur.publisher = if publisher.is_empty() {
                            None
                        } else {
                            Some(publisher)
                        };
                        out.push(cur.clone());
                    }
                    active = None;
                } else if active.as_deref() == Some(name.as_str()) {
                    let value = text_buf.trim().to_string();
                    match name.as_str() {
                        "title" => raw_title = value,
                        "link" => cur.url = if value.is_empty() { None } else { Some(value) },
                        "pubdate" => cur.published = parse_rfc2822_to_iso(&value).or_else(|| nonempty(value)),
                        "source" => raw_source = value,
                        _ => {}
                    }
                    active = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(AppError::decode("rss", format!("invalid XML: {e}"))),
            _ => {}
        }
        buf.clear();
    }
    out.sort_by(|a, b| b.published.cmp(&a.published));
    Ok(out)
}

/// Parse the Google Trends realtime RSS feed, including `ht:` traffic, picture and
/// nested `ht:news_item` elements.
pub fn parse_trending_rss(xml: &str) -> Result<Vec<TrendingItem>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_item = false;
    let mut in_news = false;
    let mut active: Option<String> = None;
    let mut text_buf = String::new();
    let mut items: Vec<TrendingItem> = Vec::new();
    let mut cur: Option<TrendingItem> = None;
    let mut news: Option<TrendArticle> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "item" {
                    in_item = true;
                    cur = Some(TrendingItem {
                        title: String::new(),
                        description: None,
                        link: None,
                        published: None,
                        approx_traffic: None,
                        traffic_label: None,
                        picture: None,
                        articles: Vec::new(),
                    });
                    active = None;
                } else if in_item && name == "news_item" {
                    in_news = true;
                    news = Some(TrendArticle {
                        title: None,
                        url: None,
                        source: None,
                    });
                    active = None;
                } else if in_item {
                    active = Some(name);
                    text_buf.clear();
                }
            }
            Ok(Event::Text(e)) => {
                if active.is_some() {
                    let t = decode_text(&e);
                    text_buf.push_str(&t);
                }
            }
            Ok(Event::CData(e)) => {
                if active.is_some() {
                    text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "news_item" && in_news {
                    if let (Some(item), Some(a)) = (cur.as_mut(), news.take()) {
                        item.articles.push(a);
                    }
                    in_news = false;
                    active = None;
                } else if name == "item" && in_item {
                    if let Some(mut item) = cur.take()
                        && !item.title.trim().is_empty()
                    {
                        item.title = item.title.trim().to_string();
                        items.push(item);
                    }
                    in_item = false;
                    active = None;
                } else if active.as_deref() == Some(name.as_str()) {
                    let value = text_buf.trim().to_string();
                    if in_news {
                        if let Some(a) = news.as_mut() {
                            match name.as_str() {
                                "news_item_title" => a.title = nonempty(value),
                                "news_item_url" => a.url = nonempty(value),
                                "news_item_source" => a.source = nonempty(value),
                                _ => {}
                            }
                        }
                    } else if let Some(item) = cur.as_mut() {
                        match name.as_str() {
                            "title" => item.title = value,
                            "description" => item.description = nonempty(strip_html(&value)),
                            "link" => item.link = nonempty(value),
                            "pubdate" => {
                                item.published = parse_rfc2822_to_iso(&value).or_else(|| nonempty(value))
                            }
                            "approx_traffic" => {
                                let digits: String = value.chars().filter(|c| c.is_ascii_digit()).collect();
                                item.approx_traffic = digits.parse::<u64>().ok();
                                item.traffic_label = nonempty(value);
                            }
                            "picture" => item.picture = nonempty(value),
                            _ => {}
                        }
                    }
                    active = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(AppError::decode("trending_rss", format!("invalid XML: {e}"))),
            _ => {}
        }
        buf.clear();
    }
    Ok(items)
}

fn nonempty(v: String) -> Option<String> {
    if v.trim().is_empty() { None } else { Some(v) }
}

fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArxivPaper {
    pub title: String,
    pub url: Option<String>,
    pub pdf_url: Option<String>,
    pub published: Option<String>,
    pub updated: Option<String>,
    pub authors: Vec<String>,
    pub summary: String,
    pub categories: Vec<String>,
}

fn arxiv_meta(e: &quick_xml::events::BytesStart<'_>, cur: &mut Option<ArxivPaper>) {
    let name = local_name(e.name().as_ref());
    if name == "category" {
        for attr in e.attributes().flatten() {
            if local_name(attr.key.as_ref()) == "term"
                && let (Some(p), Ok(v)) = (cur.as_mut(), attr.unescape_value())
            {
                p.categories.push(v.to_string());
            }
        }
    } else if name == "link" {
        let mut href = None;
        let mut title = None;
        for attr in e.attributes().flatten() {
            let key = local_name(attr.key.as_ref());
            if let Ok(v) = attr.unescape_value() {
                if key == "href" {
                    href = Some(v.to_string());
                }
                if key == "title" {
                    title = Some(v.to_string());
                }
            }
        }
        if let (Some(p), Some(href)) = (cur.as_mut(), href) {
            let is_pdf = title
                .as_deref()
                .map(|t| t.eq_ignore_ascii_case("pdf"))
                .unwrap_or(false)
                || href.contains("/pdf/");
            if is_pdf {
                p.pdf_url.get_or_insert(href);
            } else {
                p.url.get_or_insert(href);
            }
        }
    }
}

/// Parse the arXiv Atom API response.
pub fn parse_arxiv_atom(xml: &str) -> Result<Vec<ArxivPaper>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_entry = false;
    let mut active: Option<String> = None;
    let mut text_buf = String::new();
    let mut papers: Vec<ArxivPaper> = Vec::new();
    let mut cur: Option<ArxivPaper> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "entry" {
                    in_entry = true;
                    cur = Some(ArxivPaper {
                        title: String::new(),
                        url: None,
                        pdf_url: None,
                        published: None,
                        updated: None,
                        authors: Vec::new(),
                        summary: String::new(),
                        categories: Vec::new(),
                    });
                    active = None;
                } else if in_entry {
                    if name == "category" || name == "link" {
                        arxiv_meta(&e, &mut cur);
                    } else {
                        active = Some(name);
                        text_buf.clear();
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if in_entry {
                    let name = local_name(e.name().as_ref());
                    if name == "category" || name == "link" {
                        arxiv_meta(&e, &mut cur);
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if active.is_some() {
                    let t = decode_text(&e);
                    text_buf.push_str(&t);
                }
            }
            Ok(Event::CData(e)) => {
                if active.is_some() {
                    text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "entry" && in_entry {
                    if let Some(mut p) = cur.take() {
                        p.title = p.title.split_whitespace().collect::<Vec<_>>().join(" ");
                        p.summary = p.summary.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !p.title.is_empty() {
                            papers.push(p);
                        }
                    }
                    in_entry = false;
                    active = None;
                } else if active.as_deref() == Some(name.as_str()) {
                    let value = text_buf.split_whitespace().collect::<Vec<_>>().join(" ");
                    if let Some(p) = cur.as_mut() {
                        match name.as_str() {
                            "title" => p.title = value,
                            "id" => {
                                if p.url.is_none() {
                                    p.url = nonempty(value);
                                }
                            }
                            "published" => p.published = nonempty(value),
                            "updated" => p.updated = nonempty(value),
                            "summary" => p.summary = value,
                            "name" if !value.is_empty() => {
                                p.authors.push(value);
                            }
                            _ => {}
                        }
                    }
                    active = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(AppError::decode("arxiv", format!("invalid Atom XML: {e}"))),
            _ => {}
        }
        buf.clear();
    }
    Ok(papers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_news_rss_parses_and_strips_publisher_suffix() {
        let xml = r#"<?xml version="1.0"?><rss><channel>
        <item><title>Espresso is changing - The Daily Grind</title><link>https://example.com/a</link><pubDate>Mon, 22 Dec 2026 10:00:00 GMT</pubDate><source url="https://example.com">The Daily Grind</source></item>
        <item><title>Second story - Other</title><link>https://example.com/b</link><pubDate>Sun, 21 Dec 2026 10:00:00 GMT</pubDate><source url="https://other.com">Other</source></item>
        </channel></rss>"#;
        let out = parse_google_news_rss(xml).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].title, "Espresso is changing");
        assert_eq!(out[0].publisher.as_deref(), Some("The Daily Grind"));
        assert_eq!(out[0].url.as_deref(), Some("https://example.com/a"));
        assert_eq!(out[1].title, "Second story");
    }

    #[test]
    fn trending_rss_parses_ht_fields_and_articles() {
        let xml = r#"<rss xmlns:ht="https://trends.google.com/trending/rss"><channel><item>
        <title>espresso martini</title><ht:approx_traffic>200,000+</ht:approx_traffic>
        <ht:picture>https://img/x.jpg</ht:picture><link>https://trends.google.com/x</link>
        <ht:news_item><ht:news_item_title>Headline</ht:news_item_title><ht:news_item_url>https://news/x</ht:news_item_url><ht:news_item_source>Wire</ht:news_item_source></ht:news_item>
        </item></channel></rss>"#;
        let out = parse_trending_rss(xml).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "espresso martini");
        assert_eq!(out[0].approx_traffic, Some(200_000));
        assert_eq!(out[0].articles.len(), 1);
        assert_eq!(out[0].articles[0].source.as_deref(), Some("Wire"));
    }

    #[test]
    fn arxiv_atom_parses_authors_and_links() {
        let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry>
        <id>http://arxiv.org/abs/2601.00001v1</id><title>A Study of Espresso</title>
        <summary>We study crema.</summary><published>2026-01-01T00:00:00Z</published>
        <author><name>Ada Lovelace</name></author><author><name>Alan Turing</name></author>
        <link href="http://arxiv.org/abs/2601.00001v1" rel="alternate"/><link title="pdf" href="http://arxiv.org/pdf/2601.00001v1"/>
        <category term="cs.AI"/>
        </entry></feed>"#;
        let out = parse_arxiv_atom(xml).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "A Study of Espresso");
        assert_eq!(out[0].authors, vec!["Ada Lovelace", "Alan Turing"]);
        assert_eq!(
            out[0].pdf_url.as_deref(),
            Some("http://arxiv.org/pdf/2601.00001v1")
        );
        assert_eq!(out[0].categories, vec!["cs.AI"]);
    }
}
