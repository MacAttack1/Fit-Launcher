//! Game list from FitGirl's "All My Repacks, A-Z" page
//! (https://fitgirl-repacks.site/all-my-repacks-a-z/).
//!
//! The page is built with the "List Category Posts" WordPress plugin: entries
//! are links inside `ul.lcp_catlist`, and further pages are `?lcp_page0=N`.
//! Every repack gets a title-only entry in the catalog; full details are
//! filled in by the WordPress REST pass ("Rebuild index") or on demand.

use crate::db;
use crate::errors::ScrapingError;
use crate::scraping::fetch_page;
use scraper::{Html, Selector};
use std::collections::HashSet;
use tauri::AppHandle;
use tracing::{info, warn};

pub const AZ_PATH: &str = "/all-my-repacks-a-z/";
const MAX_PAGES: u32 = 300;

/// (href, title) for every repack link on one A-Z page.
pub(crate) fn parse_az_page(html: &str, site: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html);
    let primary = Selector::parse("ul.lcp_catlist li a[href]").unwrap();
    let fallback = Selector::parse("#lcp_instance_0 li a[href]").unwrap();
    let mut links: Vec<_> = doc.select(&primary).collect();
    if links.is_empty() {
        links = doc.select(&fallback).collect();
    }

    let prefix = format!("{site}/");
    links
        .into_iter()
        .filter_map(|a| {
            let href = a.value().attr("href")?.trim().to_string();
            let title = a.text().collect::<String>().trim().to_string();
            let is_post = href.starts_with(&prefix)
                && !href.contains("lcp_page")
                && !href.contains("/category/")
                && !href.contains("/tag/")
                && href.trim_end_matches('/') != site;
            (is_post && !title.is_empty()).then_some((href, title))
        })
        .collect()
}

/// Download every page of the A-Z list into the catalog as title-only entries.
/// Returns how many repacks the list contained.
pub async fn download_az_list(
    app: &AppHandle,
    mut on_page: impl FnMut(u32, usize),
) -> Result<usize, ScrapingError> {
    let site = fit_launcher_config::source_site_url();
    let mut seen = HashSet::new();

    for page in 1..=MAX_PAGES {
        let url = if page == 1 {
            format!("{site}{AZ_PATH}")
        } else {
            format!("{site}{AZ_PATH}?lcp_page0={page}")
        };
        let html = match fetch_page(&url, app).await {
            Ok(h) => h,
            Err(e) if page > 1 => {
                warn!("A-Z list: stopping at page {page}: {e}");
                break;
            }
            Err(e) => return Err(e),
        };

        let fresh: Vec<_> = parse_az_page(&html, &site)
            .into_iter()
            .filter(|(href, _)| seen.insert(href.clone()))
            .collect();
        // Past the last page the plugin repeats a page or shows none: done.
        if fresh.is_empty() {
            break;
        }

        let stubs: Vec<_> = fresh
            .into_iter()
            .map(|(href, title)| (db::hash_url(&href), href.clone(), db::extract_slug(&href), title))
            .collect();
        let conn = db::open_connection(app)?;
        db::batch_insert_sitemap_stubs(&conn, &stubs, Some("all-my-repacks-a-z"))?;
        on_page(page, seen.len());
    }

    if seen.is_empty() {
        return Err(ScrapingError::GeneralError(
            "The A-Z repack list had no games".into(),
        ));
    }
    info!("A-Z list: {} repacks", seen.len());
    Ok(seen.len())
}

/// Fill the catalog's game list: the A-Z page first, the sitemaps if that fails.
pub async fn sync_game_list(app: &AppHandle) -> Result<(), ScrapingError> {
    match download_az_list(app, |_, _| {}).await {
        Ok(_) => Ok(()),
        Err(e) => {
            warn!("A-Z list failed ({e}); falling back to sitemaps");
            crate::sitemap::download_all_sitemaps(app).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list_category_posts_markup() {
        let site = "https://fitgirl-repacks.site";
        let html = r#"<div class="entry-content">
          <ul class="lcp_catlist" id="lcp_instance_0">
            <li><a href="https://fitgirl-repacks.site/titanfall-2/" title="Titanfall 2">Titanfall 2 &#8211; Ultimate Edition</a></li>
            <li><a href="https://fitgirl-repacks.site/hades/">Hades</a></li>
          </ul>
          <ul class="lcp_paginator">
            <li><a href="https://fitgirl-repacks.site/all-my-repacks-a-z/?lcp_page0=2#lcp_instance_0" class="lcp_page">2</a></li>
          </ul></div>"#;
        let got = parse_az_page(html, site);
        assert_eq!(
            got,
            vec![
                ("https://fitgirl-repacks.site/titanfall-2/".into(), "Titanfall 2 – Ultimate Edition".into()),
                ("https://fitgirl-repacks.site/hades/".into(), "Hades".into()),
            ]
        );
        assert!(parse_az_page("<html><body><a href='x'>x</a></body></html>", site).is_empty());
    }
}
