//! The vendor CLI owns authorization and credentials. Only the local browser sees its URL.

use std::future::Future;
use std::time::Duration;

use reqwest::Url;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Child;

const MAX_LOGIN_OUTPUT: u64 = 64 * 1024;

pub(crate) async fn follow<F: Future<Output = bool>>(
    child: &mut Child,
    host: &str,
    page_wait: Duration,
    open: impl FnOnce(Url) -> F,
) -> Result<(), &'static str> {
    let stdout = child
        .stdout
        .take()
        .ok_or("Qoder CN login output is unavailable")?;
    let mut stdout = BufReader::new(stdout.take(MAX_LOGIN_OUTPUT));
    let url = tokio::time::timeout(page_wait, read_page(&mut stdout, host))
        .await
        .map_err(|_| "Qoder CN login page timed out")?
        .ok_or("Qoder CN CLI did not provide a valid sign-in page")?;
    if !open(url).await {
        return Err("could not open the Qoder CN sign-in page in the local browser");
    }
    // Drain output without retaining it. The CLI can close either pipe independently of exit.
    let mut stdout = stdout.into_inner().into_inner();
    let mut sink = tokio::io::sink();
    let drain = tokio::io::copy(&mut stdout, &mut sink);
    tokio::pin!(drain);
    let exit = tokio::select! {
        exit = child.wait() => exit,
        _ = &mut drain => child.wait().await,
    };
    if exit.is_ok_and(|exit| exit.success()) {
        Ok(())
    } else {
        Err("Qoder CN CLI exited before completing sign-in")
    }
}

async fn read_page(stdout: &mut BufReader<impl AsyncRead + Unpin>, host: &str) -> Option<Url> {
    let mut line = Vec::new();
    loop {
        if stdout.read_until(b'\n', &mut line).await.ok()? == 0 {
            return None;
        }
        if line.last() == Some(&b'\n')
            && let Ok(line) = std::str::from_utf8(&line)
            && let Some(page) = vendor_page(line, host)
        {
            return Some(page);
        }
        line.clear();
    }
}

fn vendor_page(text: &str, host: &str) -> Option<Url> {
    text.split_ascii_whitespace().find_map(|word| {
        if !word.starts_with("https://")
            || word.contains('\\')
            || word.chars().any(char::is_control)
        {
            return None;
        }
        let url = Url::parse(word).ok()?;
        (url.scheme() == "https"
            && url.host_str() == Some(host)
            && url.path() != "/"
            && url.query().is_some_and(|query| !query.is_empty())
            && url.username().is_empty()
            && url.password().is_none()
            && !word["https://".len()..]
                .split(['/', '?', '#'])
                .next()?
                .contains('@')
            && url.port().is_none())
        .then_some(url)
    })
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) async fn open_browser(url: Url) -> bool {
    use std::ptr::null;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    tokio::task::spawn_blocking(move || {
        let verb: Vec<_> = "open\0".encode_utf16().collect();
        let target: Vec<_> = url.as_str().encode_utf16().chain([0]).collect();
        // SAFETY: verb and target are NUL-terminated and remain valid for the call.
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            ) as isize
                > 32
        }
    })
    .await
    .unwrap_or(false)
}

#[cfg(not(windows))]
pub(crate) async fn open_browser(url: Url) -> bool {
    use std::process::Stdio;
    use tokio::process::Command;

    let program = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let Ok(mut child) = Command::new(program)
        .arg(url.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
        Ok(exit) => exit.is_ok_and(|exit| exit.success()),
        // On Linux the opener can remain attached to a newly started browser.
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_https_vendor_host_is_opened() {
        for text in [
            "http://qoder.cn/a",
            "https://qoder.cn",
            "https://qoder.cn.evil.example/a?challenge=mock",
            "https://user@qoder.cn/a?challenge=mock",
            "https://@qoder.cn/a?challenge=mock",
            "https://qoder.cn:8443/a?challenge=mock",
            "https://qoder.cn@evil.example/a?challenge=mock",
            "https://qoder.cn\\@evil.example/a?challenge=mock",
        ] {
            assert!(vendor_page(text, "qoder.cn").is_none(), "{text}");
        }
        assert!(vendor_page("Open https://qoder.cn/device?challenge=mock", "qoder.cn").is_some());
    }

    #[tokio::test]
    async fn a_cli_that_never_prints_a_page_times_out_without_opening_a_browser() {
        let mut child = tokio::process::Command::new("node")
            .args(["-e", "setInterval(() => {}, 1000)"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = follow(
            &mut child,
            "qoder.cn",
            Duration::from_millis(50),
            |_| async { panic!("no browser should be opened") },
        )
        .await;
        assert_eq!(result, Err("Qoder CN login page timed out"));
    }
}
