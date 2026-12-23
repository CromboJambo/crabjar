//! Integration tests for crabjar-browser.
//! These tests exercise the actual Playwright subprocess wrapper.

use crabjar_browser::BrowserSession;

/// True when the `obscura` browser-server binary is available on PATH.
///
/// These integration tests spawn a real `obscura serve` process; they skip
/// (green, no assertions) when the binary is absent — matching the crate's
/// graceful-failure design for obscura-less environments (the lib.rs unit
/// test asserts the spawn error propagates cleanly) and keeping CI honest
/// on runners without it installed. If obscura is ever added to CI, these
/// tests start running automatically.
fn obscura_available() -> bool {
    std::process::Command::new("obscura")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

#[tokio::test]
async fn test_start_and_close() {
    if !obscura_available() {
        eprintln!("skipping: obscura binary not available");
        return;
    }

    let mut session = BrowserSession::new();

    // Start browser
    let result = session.start().await;
    assert!(
        result.is_ok(),
        "Failed to start browser: {:?}",
        result.err()
    );

    let result = result.unwrap();
    assert_eq!(result["status"], "started");

    // Close browser
    let result = session.close().await;
    assert!(
        result.is_ok(),
        "Failed to close browser: {:?}",
        result.err()
    );
}

#[tokio::test]
async fn test_navigate_and_get_title() {
    if !obscura_available() {
        eprintln!("skipping: obscura binary not available");
        return;
    }

    let mut session = BrowserSession::new();

    // Start browser
    session.start().await.unwrap();

    // Navigate to example.com
    let result = session.navigate("https://example.com").await;
    assert!(result.is_ok(), "Failed to navigate: {:?}", result.err());

    let result = result.unwrap();
    assert_eq!(result["status"], "success");
    assert!(result["title"].as_str().unwrap().contains("Example"));

    // Close browser
    session.close().await.unwrap();
}

#[tokio::test]
async fn test_evaluate_javascript() {
    if !obscura_available() {
        eprintln!("skipping: obscura binary not available");
        return;
    }

    let mut session = BrowserSession::new();

    // Start browser
    session.start().await.unwrap();

    // Navigate to a page
    session.navigate("https://example.com").await.unwrap();

    // Evaluate JavaScript
    let result = session.evaluate("document.title").await;
    assert!(result.is_ok(), "Failed to evaluate: {:?}", result.err());

    let result = result.unwrap();
    assert_eq!(result["status"], "success");
    assert!(result["result"].as_str().unwrap().contains("Example"));

    // Close browser
    session.close().await.unwrap();
}

#[tokio::test]
async fn test_get_text_content() {
    if !obscura_available() {
        eprintln!("skipping: obscura binary not available");
        return;
    }

    let mut session = BrowserSession::new();

    // Start browser
    session.start().await.unwrap();

    // Navigate to a page
    session.navigate("https://example.com").await.unwrap();

    // Get text content
    let result = session.text_content(None).await;
    assert!(
        result.is_ok(),
        "Failed to get text content: {:?}",
        result.err()
    );

    let result = result.unwrap();
    assert_eq!(result["status"], "success");
    // The body text says "This domain is for use in documentation examples"
    assert!(
        result["text"]
            .as_str()
            .unwrap()
            .contains("documentation examples")
    );

    // Close browser
    session.close().await.unwrap();
}

#[tokio::test]
async fn test_screenshot() {
    if !obscura_available() {
        eprintln!("skipping: obscura binary not available");
        return;
    }

    let mut session = BrowserSession::new();

    // Start browser
    session.start().await.unwrap();

    // Navigate to a page
    session.navigate("https://example.com").await.unwrap();

    // Take screenshot (base64)
    let result = session.screenshot(None).await;
    assert!(
        result.is_ok(),
        "Failed to take screenshot: {:?}",
        result.err()
    );

    let result = result.unwrap();
    assert_eq!(result["status"], "success");
    assert!(result["data"].as_str().is_some(), "Screenshot data missing");

    // Close browser
    session.close().await.unwrap();
}
