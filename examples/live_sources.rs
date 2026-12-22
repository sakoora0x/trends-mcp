use trends_mcp::config::Settings;
use trends_mcp::engine::{CallCtx, Engine};
use trends_mcp::sources::{
    autocomplete, developer, google_news, hackernews, research, social, trends, wikipedia,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut s = Settings::from_env()?;
    s.disk_enabled = false;
    s.archive_enabled = false;
    // Respect an explicit env override, otherwise be gentle with Google.
    if std::env::var("TRENDS_GOOGLE_MIN_INTERVAL").is_err() {
        s.google_min_interval = 4.0;
    }
    if std::env::var("TRENDS_RETRIES").is_err() {
        s.retries = 1;
    }
    let e = Engine::new(s)?;
    let ctx = CallCtx::new("live");
    let q = trends::TrendQuery::new(vec!["espresso".into()], "today 3-m", "US", 0, "");
    match trends::interest_over_time(&e, &ctx, &q, "en-US").await {
        Ok(series) => println!(
            "TRENDS OK points={} first={:?} last={:?} partial_last={}",
            series.points.len(),
            series.points.first(),
            series.points.last(),
            series.partial_last
        ),
        Err(err) => println!("TRENDS ERR: {err}"),
    }
    match trends::related_queries(&e, &ctx, "espresso", "today 3-m", "US", 0, "", "en-US").await {
        Ok(r) => println!(
            "RELATED OK top={} rising={} top0={:?} rising0={:?}",
            r.top.len(),
            r.rising.len(),
            r.top.first(),
            r.rising.first()
        ),
        Err(err) => println!("RELATED ERR: {err}"),
    }
    match trends::interest_by_region(&e, &ctx, &q, "REGION", "en-US").await {
        Ok(r) => println!("REGIONS OK rows={} first={:?}", r.rows.len(), r.rows.first()),
        Err(err) => println!("REGIONS ERR: {err}"),
    }
    match autocomplete::suggest(&e, &ctx, "how to espresso", "US").await {
        Ok(r) => println!("SUGGEST OK {:?}", r.suggestions),
        Err(err) => println!("SUGGEST ERR: {err}"),
    }
    match google_news::search(&e, &ctx, "espresso", "US").await {
        Ok(a) => println!("NEWS OK n={} first={:?}", a.len(), a.first()),
        Err(err) => println!("NEWS ERR: {err}"),
    }
    match wikipedia::attention(&e, &ctx, "Espresso", "en", 30).await {
        Ok((w, p)) => println!(
            "WIKI OK exact={} title={:?} views={} pts={}",
            w.exact,
            w.title,
            p.total_views,
            p.points.len()
        ),
        Err(err) => println!("WIKI ERR: {err}"),
    }
    match hackernews::stories(&e, &ctx, "espresso", Some(365), 5).await {
        Ok(s) => println!("HN OK n={} first={:?}", s.len(), s.first()),
        Err(err) => println!("HN ERR: {err}"),
    }
    match social::bluesky(&e, &ctx, "espresso", 5).await {
        Ok(s) => println!("BSKY OK n={} first={:?}", s.len(), s.first()),
        Err(err) => println!("BSKY ERR: {err}"),
    }
    match social::lemmy(&e, &ctx, "espresso", social::SocialWindow::Month, 5).await {
        Ok(s) => println!("LEMMY OK n={} first={:?}", s.len(), s.first()),
        Err(err) => println!("LEMMY ERR: {err}"),
    }
    match social::mastodon(&e, &ctx, "espresso", 5).await {
        Ok(s) => println!("MASTO OK n={} first={:?}", s.len(), s.first()),
        Err(err) => println!("MASTO ERR: {err}"),
    }
    match developer::github_repos(&e, &ctx, "espresso", 3).await {
        Ok(s) => println!("GITHUB REPOS OK n={} first={:?}", s.items.len(), s.items.first()),
        Err(err) => println!("GITHUB REPOS ERR: {err}"),
    }
    match developer::github_issues(&e, &ctx, "espresso", 3).await {
        Ok(s) => println!("GITHUB ISSUES OK n={} first={:?}", s.items.len(), s.items.first()),
        Err(err) => println!("GITHUB ISSUES ERR: {err}"),
    }
    match developer::stackexchange(&e, &ctx, "espresso", "coffee", 3).await {
        Ok(s) => println!("STACK OK n={} first={:?}", s.items.len(), s.items.first()),
        Err(err) => println!("STACK ERR: {err}"),
    }
    match research::arxiv(&e, &ctx, "espresso", 3).await {
        Ok(s) => println!("ARXIV OK n={} first={:?}", s.len(), s.first()),
        Err(err) => println!("ARXIV ERR: {err}"),
    }
    println!("META {}", ctx.meta());
    println!("STATUS {}", serde_json::to_string_pretty(&e.source_statuses())?);
    Ok(())
}
