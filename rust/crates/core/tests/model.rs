use serde_json::{Value, json};
use turbodl_core::model::{Category, DownloadRecord, DownloadResponse, StateFile};

#[test]
fn record_round_trips_electron_json() {
    let input = json!({
        "id": "abc123",
        "kind": "http",
        "url": "https://example.com/file.zip",
        "pageUrl": "https://example.com/",
        "filename": "file.zip",
        "dir": "C:\\Downloads",
        "category": "archives",
        "size": 3145728,
        "received": 1048576,
        "status": "paused",
        "error": "boom",
        "headers": {"Referer": "https://example.com/", "User-Agent": "x"},
        "resumable": true,
        "etag": "\"e1\"",
        "lastModified": "Wed, 01 Jan 2025 00:00:00 GMT",
        "segments": [
            {"start": 0, "end": 1048575, "received": 1048576},
            {"start": 1048576, "end": 2097151, "received": 0},
            {"start": 2097152, "end": 3145727, "received": 0}
        ],
        "ytdlp": {"formatSelector": "best", "audioOnly": false},
        "stream": {"origin": {"type": "hls", "url": "u", "variant": null}, "output": "mp4", "tracks": [], "future": {"a": [1, 2]}},
        "viaScheduler": false,
        "createdAt": 1760000000000i64,
        "completedAt": 1760000005000i64
    });
    let record: DownloadRecord = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(record.category, Category::Archives);
    assert_eq!(record.segments.len(), 3);
    assert_eq!(serde_json::to_value(&record).unwrap(), input);
}

#[test]
fn minimal_record_omits_absent_options() {
    let input = json!({
        "id": "a", "kind": "http", "url": "https://e.com/a", "filename": "a", "dir": "d",
        "category": "other", "size": null, "received": 0, "status": "queued",
        "headers": {}, "resumable": false, "segments": [], "viaScheduler": false, "createdAt": 1
    });
    let record: DownloadRecord = serde_json::from_value(input.clone()).unwrap();
    let out = serde_json::to_value(&record).unwrap();
    for key in ["error", "etag", "completedAt", "pageUrl", "ytdlp", "stream"] {
        assert!(out.get(key).is_none(), "{key} should be omitted");
    }
    assert_eq!(out["size"], Value::Null);
    assert_eq!(out, input);
}

#[test]
fn category_order_and_labels() {
    let labels: Vec<_> = Category::ALL.iter().map(|c| c.label()).collect();
    assert_eq!(
        labels,
        [
            "Video",
            "Music",
            "Programs",
            "Archives",
            "Documents",
            "Images",
            "Other"
        ]
    );
}

#[test]
fn download_response_is_untagged() {
    assert_eq!(
        serde_json::to_value(DownloadResponse::accepted()).unwrap(),
        json!({"accepted": true})
    );
    assert_eq!(
        serde_json::to_value(DownloadResponse::rejected("nope")).unwrap(),
        json!({"accepted": false, "reason": "nope"})
    );
    let back: DownloadResponse =
        serde_json::from_value(json!({"accepted": false, "reason": "x"})).unwrap();
    assert_eq!(back, DownloadResponse::rejected("x"));
}

#[test]
fn state_file_round_trips() {
    let input = json!({"version": 1, "downloads": []});
    let state: StateFile = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(serde_json::to_value(&state).unwrap(), input);
}
