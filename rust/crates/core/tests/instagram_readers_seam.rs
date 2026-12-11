//! The readers as the services will use them: pages from a `PageFactory`, each reader's future `Send` (the services'
//! traits are `async_trait`s), and a profile feed as a backup's `PageSource` with nothing in between.

use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use turbodl_core::instagram::backup::{PageSource, SourceError};
use turbodl_core::instagram::collections::{self, CollectionsOptions, load_collections};
use turbodl_core::instagram::driver::{PageDriver, PageFactory, ProfileDriver, TaggedDriver};
use turbodl_core::instagram::fake_page::{FakePage, FakePages, FakeScript};
use turbodl_core::instagram::finder::{self, FinderOptions, InstagramFinder};
use turbodl_core::instagram::links::InstagramLink;
use turbodl_core::instagram::posts_request::{posts_request, tagged_request};
use turbodl_core::instagram::profile::SIGNED_OUT_POSTS_QUERY;
use turbodl_core::instagram::profile_feed::{
    self, ProfileFeed, ProfileFeedOptions, SignedOutState,
};
use turbodl_core::instagram::saved::SavedPage;
use turbodl_core::instagram::signed_out::OperationIds;
use turbodl_core::instagram::tagged_feed::{TaggedFeed, TaggedFeedOptions, TaggedSource};

const PROFILE_PAGE: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-page.json");
const LOGGED_OUT_PAGE: &str = include_str!(
    "../../../../packages/shared/src/instagram/fixtures/instagram-profile-loggedout.json"
);
const NEXT_ANSWER: &str =
    include_str!("../../../../packages/shared/src/instagram/fixtures/instagram-profile-next.json");

fn send<T: Send>(value: T) -> T {
    value
}

/// A backup's listing over a profile feed, as Task 8 will write it.
struct FeedPages(ProfileFeed);

#[async_trait]
impl PageSource for FeedPages {
    async fn page(
        &self,
        cursor: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<SavedPage, SourceError> {
        self.0.page(cursor.as_deref(), Some(cancel)).await
    }
}

fn own_state() -> &'static SignedOutState {
    let ids: &'static OperationIds = Box::leak(Box::new(OperationIds::new()));
    Box::leak(Box::new(SignedOutState::new(ids)))
}

#[tokio::test(start_paused = true)]
async fn every_reader_takes_a_factorys_page_and_its_futures_are_send() {
    let pages = FakePages::new([
        FakePage::new(FakeScript::documents(vec![])),
        FakePage::new(FakeScript::documents(vec![])),
        FakePage::new(FakeScript {
            steps: vec![serde_json::from_str(PROFILE_PAGE).unwrap()],
            resends: vec![Ok(Some(turbodl_core::instagram::driver::Answer {
                status: 200,
                text: NEXT_ANSWER.into(),
            }))],
            ..FakeScript::default()
        }),
        FakePage::new(FakeScript::documents(vec![])),
    ]);
    let factory: Arc<dyn PageFactory> = Arc::new(pages.clone());

    // the finder opens a page per look
    let opener = factory.clone();
    let finder = InstagramFinder::new(
        Arc::new(move || -> Arc<dyn PageDriver> {
            Arc::<dyn ProfileDriver>::from(opener.open(&[], posts_request))
        }),
        FinderOptions {
            poll: 5,
            timeout: 20,
            ..FinderOptions::default()
        },
    );
    let link = InstagramLink::Post { code: "C1".into() };
    send(finder.find(&link, None)).await;

    let saved: Arc<dyn PageDriver> =
        Arc::<dyn ProfileDriver>::from(factory.open(&[], posts_request));
    let o = CollectionsOptions {
        poll: 5,
        timeout: 20,
        ..CollectionsOptions::default()
    };
    assert_eq!(send(load_collections(saved, "someone", &o)).await, Ok(None));

    let driver: Arc<dyn ProfileDriver> = Arc::from(factory.open(&[], posts_request));
    let feed = ProfileFeed::new(
        driver,
        "sample.user",
        ProfileFeedOptions {
            poll: 5,
            signed_out: own_state(),
            ..ProfileFeedOptions::default()
        },
    );
    send(feed.profile()).await.unwrap();
    assert!(send(feed.more_highlights(None)).await.unwrap().is_none());
    let source: Arc<dyn PageSource> = Arc::new(FeedPages(feed));
    let cancel = CancellationToken::new();
    let first = send(source.page(None, &cancel)).await.unwrap();
    assert_eq!(first.next.as_deref(), Some("cursor-2"));
    let next = send(source.page(first.next, &cancel)).await.unwrap();
    assert_eq!(next.posts.len(), 2);

    let tagged: Arc<dyn TaggedDriver> =
        Arc::<dyn ProfileDriver>::from(factory.open(&[], tagged_request));
    let tagged = TaggedFeed::new(
        tagged,
        "someone",
        TaggedFeedOptions {
            poll: 5,
            first_load: 20,
            ..TaggedFeedOptions::default()
        },
    );
    assert!(send(tagged.load()).await.is_err());
    assert!(send(tagged.page(None, None)).await.is_err());

    let opened = pages.opened();
    assert_eq!(opened.len(), 4);
    assert!(opened.iter().all(|o| o.page.record().loads.len() == 1));
}

#[tokio::test(start_paused = true)]
async fn a_signed_out_feed_pages_on_as_a_page_source_and_stops_when_called_off() {
    let state = own_state();
    let page = FakePage::new(FakeScript {
        steps: vec![serde_json::from_str(LOGGED_OUT_PAGE).unwrap()],
        ..FakeScript::default()
    });
    let feed = ProfileFeed::new(
        Arc::new(page.clone()),
        "sample.user",
        ProfileFeedOptions {
            poll: 5,
            op_wait: 10,
            signed_out: state,
            ..ProfileFeedOptions::default()
        },
    );
    feed.profile().await.unwrap();
    assert!(feed.limited());
    state.ids.note(&format!(
        "__d(\"{SIGNED_OUT_POSTS_QUERY}_instagramRelayOperation\",[],(function(t,n,r,o,a,i){{a.exports=\"111\"}}),null);"
    ));
    let source = FeedPages(feed);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = source.page(Some("c1".into()), &cancel).await.unwrap_err();
    assert_eq!(err.to_string(), "Cancelled.");
    assert!(page.record().queries.is_empty());
}

/// The waits are map 4.2's (the Electron app's), whatever the tests pass.
#[test]
fn the_readers_wait_as_the_electron_app_does() {
    let f = FinderOptions::default();
    assert_eq!((f.poll, f.timeout, finder::LOOK), (500, 12_000, 3000));
    assert!(f.signed_in);
    let c = CollectionsOptions::default();
    assert_eq!(
        (
            c.poll,
            c.timeout,
            c.max_scrolls,
            collections::QUIET_LOOKS,
            collections::LOOK
        ),
        (500, 20_000, 10, 4, 2000)
    );
    let p = ProfileFeedOptions::default();
    assert_eq!(
        (
            p.poll,
            p.first_load,
            p.tray_wait,
            p.op_wait,
            p.request_wait,
            profile_feed::LOOK
        ),
        (500, 15_000, 2000, 3000, 6000, 3000)
    );
    assert!(!p.signed_in);
    let t = TaggedFeedOptions::default();
    assert_eq!((t.poll, t.first_load, t.request_wait), (500, 15_000, 6000));
    for site in [&f.site, &c.site, &p.site, &t.site] {
        assert_eq!(site, "https://www.instagram.com");
    }
}
