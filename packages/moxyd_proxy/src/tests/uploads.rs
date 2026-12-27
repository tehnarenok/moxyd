use futures::stream;
use serde_json::json;

use super::*;

#[tokio::test]
async fn json_of_a_file() {
    let env = Env::new();
    let answer = env.upload(SAFE, USER, "files", b"%PDF-1.7 text").await;
    assert_eq!(answer.status, 201);
    assert_eq!(answer.header("content-type"), "application/json");
    answer.assert_common(true);
    let json = answer.json();
    let id = json["id"].as_str().unwrap();
    assert_eq!(
        json,
        json!({
            "id": id,
            "content_type": "application/pdf",
            "size": 13,
            "orig": format!("https://media.example.com/moxyd/safe/users/123/files/{id}/_orig"),
        })
    );
}

#[tokio::test]
async fn json_of_an_image() {
    let env = Env::new();
    let answer = env.upload(SAFE, "", "images", png()).await;
    assert_eq!(answer.status, 201);
    let json = answer.json();
    let id = json["id"].as_str().unwrap();
    assert!(json["width"].as_u64().unwrap() > 0);
    // No `orig`, because `serve_orig` is off.
    assert_eq!(
        json,
        json!({
            "id": id,
            "content_type": "image/png",
            "size": png().len(),
            "width": json["width"],
            "height": json["height"],
            "url_template": format!("https://media.example.com/moxyd/safe/images/{id}/{{variant}}"),
            "variants": {
                "same": { "formats": ["webp", "jpeg"] },
                "small": { "formats": ["webp", "png"] },
            },
        })
    );

    let json = env.upload(SAFE, USER, "images", jpeg()).await.json();
    let orig = json["orig"].as_str().unwrap();
    assert!(orig.ends_with("/_orig"), "{orig}");
}

/// Only the URLs change, not the route of the upload.
#[tokio::test]
async fn json_without_moxyd() {
    let env = Env::with(|_, proxy| {
        proxy.buckets.get_mut(SAFE).unwrap().public_url = PublicUrl {
            base: "https://safe.example.com/a".into(),
            with_moxyd: false,
        };
    });
    let json = env.upload(SAFE, USER, "images", png()).await.json();
    let start = format!(
        "https://safe.example.com/a/safe/users/123/images/{}",
        json["id"].as_str().unwrap()
    );
    assert_eq!(json["orig"], format!("{start}/_orig"));
    assert_eq!(json["url_template"], format!("{start}/{{variant}}"));
}

#[tokio::test]
async fn refused_uploads() {
    let env = Env::new();
    let large = vec![0; MAX_FILE as usize + 1];

    let answer = env.call("POST", "/safe/files", &[]).await;
    answer.assert_error(401, "unauthorized");
    let foreign = env.upload_path(SAFE, "", "files");
    let foreign = foreign.replace("/safe/", "/safe/public/");
    let answer = env.call("POST", &foreign, &[]).await;
    answer.assert_error(403, "forbidden");
    let repeated = env.upload_path(SAFE, "", "files") + "&token=a";
    let answer = env.call("POST", &repeated, &[]).await;
    answer.assert_error(400, "bad_request");
    let answer = env.call("POST", "/other/files?token=a", &[]).await;
    answer.assert_error(404, "not_found");
    let answer = env.upload(STRICT, "", "files", b"text").await;
    answer.assert_error(400, "bad_request");
    let answer = env.upload(STRICT, "/a", "files", b"text").await;
    answer.assert_error(415, "type_not_allowed");
    let answer = env.upload(SAFE, "", "images", b"text").await;
    answer.assert_error(415, "type_not_allowed");
    let answer = env.upload(SAFE, "", "images", &png()[..50]).await;
    answer.assert_error(422, "invalid_image");
    let answer = env.upload(SAFE, "", "files", &large).await;
    answer.assert_error(413, "too_large");

    // The announced size is enough.
    let path = env.upload_path(SAFE, "", "files");
    let size = large.len().to_string();
    let answer = env.call("POST", &path, &[("content-length", &size)]).await;
    answer.assert_error(413, "too_large");
}

#[tokio::test]
async fn content_headers() {
    let env = Env::new();
    let path = env.upload_path(SAFE, "", "files");
    let send = async |name: &str, value: &str| {
        let request = request("POST", &path, &[(name, value)], "text");
        env.send(request).await
    };

    let answer = send("content-type", "Multipart/Form-Data; boundary=x").await;
    answer.assert_error(415, "type_not_allowed");
    let json = answer.json();
    let message = json["message"].as_str().unwrap();
    assert!(message.contains("the file itself"), "{message}");
    let answer = send("content-encoding", "gzip").await;
    answer.assert_error(415, "type_not_allowed");

    assert_eq!(send("content-encoding", "identity").await.status, 201);
    // Not trusted, but no reason to refuse.
    let answer = send("content-type", "text/html").await;
    assert_eq!(answer.json()["content_type"], "application/octet-stream");
}

/// Larger than the limit that axum has by default.
#[tokio::test]
async fn axum_does_not_limit_the_body() {
    let env = Env::with(|core, _| {
        let files = core.buckets.get_mut(SAFE).unwrap().files.as_mut();
        files.unwrap().max_size = 10 << 20;
    });
    let data = numbers(5 << 20);
    let answer = env.upload(SAFE, "", "files", &data).await;
    assert_eq!(answer.json()["size"], data.len());
}

#[tokio::test]
async fn slow_uploads() {
    let env = Env::new();
    let path = env.upload_path(SAFE, "", "files");
    let body = Body::from_stream(stream::pending::<Result<Vec<u8>, axum::Error>>());
    let answer = env.send(request("POST", &path, &[], body)).await;
    answer.assert_error(408, "timeout");
}
