//! The account's collections from its saved page (TS `apps/desktop/test/instagram/collections.test.ts`).

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use turbodl_core::instagram::collections::{CollectionsOptions, load_collections};
use turbodl_core::instagram::fake_page::{FakePage, FakeScript};

const COLLECTIONS_1: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-collections-1.json");
const COLLECTIONS_2: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-collections-2.json");

/// A saved page whose documents move on one step per scroll; the last step stays.
fn scrolled(steps: Vec<Vec<String>>) -> FakePage {
    FakePage::new(FakeScript {
        steps,
        steps_by_scroll: true,
        ..FakeScript::default()
    })
}

/// A collections list of `n` own collections that always says more are coming.
fn growing(n: usize) -> String {
    let edges: Vec<serde_json::Value> = (0..n)
        .map(|k| {
            serde_json::json!({ "node": {
                "__typename": "MediaCollection",
                "collection_id": format!("{}", 200 + k),
                "collection_name": format!("C{k}"),
            } })
        })
        .collect();
    serde_json::json!({ "data": { "viewer": { "collections_unified_with_auto_collections": {
        "edges": edges,
        "page_info": { "has_next_page": true },
    } } } })
    .to_string()
}

fn options(timeout: u64, max_scrolls: u32) -> CollectionsOptions {
    CollectionsOptions {
        poll: 5,
        timeout,
        max_scrolls,
        ..CollectionsOptions::default()
    }
}

async fn load(
    page: &FakePage,
    o: CollectionsOptions,
) -> Option<Vec<turbodl_core::instagram::saved::SavedCollection>> {
    load_collections(Arc::new(page.clone()), "sample.user", &o)
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn scrolls_once_per_new_batch_until_the_page_says_there_are_no_more() {
    let page = scrolled(vec![
        vec![COLLECTIONS_1.into()],
        vec![COLLECTIONS_1.into(), COLLECTIONS_2.into()],
    ]);
    let list = load(&page, options(2000, 10)).await.unwrap();
    assert_eq!(
        list.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        ["All posts", "Trips", "Recipes", "Music"]
    );
    let record = page.record();
    assert_eq!(record.scrolls, 1);
    assert_eq!(
        record.loads,
        ["https://www.instagram.com/sample.user/saved/"]
    );
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn answers_none_when_the_page_lists_nothing_in_time() {
    let page = scrolled(vec![vec![]]);
    assert_eq!(load(&page, options(100, 10)).await, None);
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn stops_after_the_most_scrolls_it_may_do() {
    let page = scrolled((1..=4).map(|n| vec![growing(n)]).collect());
    let list = load(&page, options(2000, 2)).await.unwrap();
    assert_eq!(page.record().scrolls, 2);
    assert_eq!(list.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn stops_when_scrolling_brings_nothing_new() {
    let page = scrolled(vec![vec![growing(1)]]);
    let started = Instant::now();
    let list = load(&page, options(60_000, 10)).await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(2000));
    assert_eq!(page.record().scrolls, 1);
    assert_eq!(list.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn stops_at_instagrams_sign_in_page_and_keeps_what_was_listed() {
    let page = FakePage::new(FakeScript {
        steps: vec![vec![COLLECTIONS_1.into()]],
        lands_on: Some("https://www.instagram.com/accounts/login/".into()),
        ..FakeScript::default()
    });
    let started = Instant::now();
    assert_eq!(load(&page, options(60_000, 10)).await, None);
    assert!(started.elapsed() < Duration::from_millis(2000));
    assert_eq!(page.record().looks, 0);
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn loads_from_the_stand_in_site_when_given_one() {
    let page = scrolled(vec![vec![COLLECTIONS_1.into(), COLLECTIONS_2.into()]]);
    let o = CollectionsOptions {
        site: "http://127.0.0.1:4567".into(),
        ..options(2000, 10)
    };
    assert!(load(&page, o).await.is_some());
    assert_eq!(
        page.record().loads,
        ["http://127.0.0.1:4567/sample.user/saved/"]
    );
}

#[tokio::test(start_paused = true)]
async fn says_why_when_the_page_cant_be_opened() {
    let page = FakePage::new(FakeScript {
        steps: vec![vec![]],
        load_error: Some("No Chrome or Edge was found.".into()),
        ..FakeScript::default()
    });
    let started = Instant::now();
    let o = options(60_000, 10);
    assert_eq!(
        load_collections(Arc::new(page.clone()), "sample.user", &o).await,
        Err("No Chrome or Edge was found.".to_string())
    );
    assert!(started.elapsed() < Duration::from_millis(2000));
    assert!(page.wait_closed().await);
}

#[tokio::test(start_paused = true)]
async fn answers_without_waiting_for_the_page_to_close() {
    let page = FakePage::new(FakeScript {
        steps: vec![vec![COLLECTIONS_1.into(), COLLECTIONS_2.into()]],
        close_blocks: true,
        ..FakeScript::default()
    });
    let o = options(2000, 10);
    let watchdog = page.release_after(Duration::from_secs(10));
    let listed = load_collections(Arc::new(page.clone()), "sample.user", &o).await;
    assert!(
        !watchdog.disarm(),
        "the answer waited for the page to close"
    );
    assert!(matches!(listed, Ok(Some(_))));
    page.release_close();
    assert!(page.wait_closed().await);
}
