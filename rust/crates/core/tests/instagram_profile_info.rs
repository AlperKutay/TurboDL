//! One profile read for an API client (`ProfileService::read_profile`): the profile as its own page shows it, read
//! once through a page of its own in the jobs' read slot and the account's pace, never the screen's.

mod instagram_profiles_rig;

use serde_json::json;
use turbodl_core::instagram::driver::NO_BROWSER;
use turbodl_core::instagram::profile::InstagramProfile;
use turbodl_core::instagram::profile_info::ProfileInfo;
use turbodl_core::instagram::profile_service::ProfileResult;
use turbodl_core::instagram::saved::SavedErrorKind;
use turbodl_core::instagram::saved_service::SavedPageResult;
use turbodl_core::instagram::texts::profile_showed_nothing;

use instagram_profiles_rig::*;

/// Someone private, as a signed-in visitor who follows them sees them.
fn locked() -> InstagramProfile {
    InstagramProfile {
        id: "5100000000000000009".into(),
        username: "quiet.one".into(),
        full_name: "Quiet One".into(),
        is_private: true,
        following: true,
        picture: Some("https://cdn.test/ig/pic.jpg".into()),
        post_count: Some(12),
    }
}

fn signed_in_site() -> Rig {
    let rig = rig(profiles(vec![
        ProfileSpec::new(locked(), vec![vec![photo_post("p1")]]),
        ProfileSpec::new(
            InstagramProfile {
                following: true,
                post_count: Some(5),
                ..public_profile()
            },
            vec![vec![photo_post("p2")]],
        ),
    ]));
    rig.sign_in();
    rig
}

#[tokio::test]
async fn reads_a_public_profile_signed_out_as_limited_and_closes_its_page() {
    let rig = rig(signed_out_site());
    let info = rig.service.read_profile("Sample.User").await;
    assert_eq!(
        info,
        ProfileInfo::Profile {
            profile: public_profile(),
            limited: Some(true),
        }
    );
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({
            "type": "profile",
            "profile": {
                "id": "5100000000000000001",
                "username": "sample.user",
                "fullName": "Sample User",
                "isPrivate": false,
                "following": false,
            },
            "limited": true,
        })
    );
    // opened by its lowercased name, without the session, and closed once read
    assert_eq!(
        rig.fake.opened_with(),
        [("sample.user".to_string(), vec![])]
    );
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn reads_a_private_profile_signed_in_from_its_own_flag() {
    let rig = signed_in_site();
    let info = rig.service.read_profile("quiet.one").await;
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({
            "type": "profile",
            "profile": {
                "id": "5100000000000000009",
                "username": "quiet.one",
                "fullName": "Quiet One",
                "isPrivate": true,
                "following": true,
                "picture": "https://cdn.test/ig/pic.jpg",
                "postCount": 12,
            },
        })
    );
    assert_eq!(rig.fake.opened_with()[0].1, ["sessionid", "csrftoken"]);
    assert_eq!(rig.closed().await, ["quiet.one"]);
}

#[tokio::test]
async fn leaves_the_screens_open_profile_alone() {
    let rig = signed_in_site();
    assert!(matches!(
        rig.service.load("sample.user").await,
        ProfileResult::Profile { .. }
    ));
    let info = rig.service.read_profile("sample.user").await;
    assert!(matches!(info, ProfileInfo::Profile { .. }), "{info:?}");
    assert_eq!(rig.fake.opened(), ["sample.user", "sample.user"]);
    // only its own page is closed; the screen's still pages on
    assert_eq!(rig.closed().await, ["sample.user"]);
    assert!(matches!(
        rig.service.page("sample.user", None).await,
        SavedPageResult::Page { .. }
    ));
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn says_instagram_showed_nothing_for_a_profile_its_page_never_shows() {
    let rig = signed_in_site();
    assert_eq!(
        rig.service.read_profile("No.Such.Name").await,
        ProfileInfo::Failed {
            message: profile_showed_nothing("no.such.name"),
        }
    );
    assert_eq!(rig.closed().await, ["no.such.name"]);
}

#[tokio::test]
async fn opens_no_page_while_instagrams_slow_down_holds() {
    let rig = rig(signed_out_site());
    rig.pacer.hold();
    assert_eq!(
        rig.service.read_profile("sample.user").await,
        ProfileInfo::RateLimited
    );
    assert!(rig.fake.opened().is_empty());
}

#[tokio::test]
async fn a_slow_down_on_its_page_holds_the_account() {
    let rig = rig(signed_out_site());
    rig.fake.tweaks().profile_fails = Some(SavedErrorKind::RateLimited);
    assert_eq!(
        rig.service.read_profile("sample.user").await,
        ProfileInfo::RateLimited
    );
    assert!(rig.pacer.held());
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn the_login_wall_is_a_slow_down_signed_out_and_the_sessions_end_signed_in() {
    let rig = rig(signed_out_site());
    rig.fake.tweaks().profile_fails = Some(SavedErrorKind::SignedOut);
    assert_eq!(
        rig.service.read_profile("sample.user").await,
        ProfileInfo::RateLimited
    );
    assert!(rig.pacer.held());

    let rig = signed_in_site();
    rig.fake.tweaks().profile_fails = Some(SavedErrorKind::SignedOut);
    let info = rig.service.read_profile("sample.user").await;
    assert_eq!(info, ProfileInfo::SignedOut);
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({ "type": "signedOut" })
    );
    assert!(!rig.pacer.held());
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn says_why_when_no_page_can_be_opened() {
    let rig = rig(signed_out_site());
    rig.fake.tweaks().profile_error = Some(NO_BROWSER.into());
    let info = rig.service.read_profile("sample.user").await;
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({ "type": "failed", "message": NO_BROWSER })
    );
    assert_eq!(rig.closed().await, ["sample.user"]);
}

#[tokio::test]
async fn reads_in_the_shared_read_slot_3_to_6_s_apart_signed_in_too() {
    let rig = signed_in_site();
    rig.service.read_profile("quiet.one").await;
    rig.service.read_profile("sample.user").await;
    let opened = rig.fake.opened_at();
    assert_eq!(opened.len(), 2);
    let gap = opened[1] - opened[0];
    assert!((3000..=6000).contains(&gap), "{gap}");
}
