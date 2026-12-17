//! Вход как в оригинальном клиенте: страница OAuth Яндекса возвращает токен на адрес
//! music-application://desktop/oauth. Окно входа живёт в отдельном процессе: когда он
//! закрывается, память WebView2 освобождается, а основное окно о нём не знает.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, Instant};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

use crate::api;

const AUTHORIZE: &str = "https://oauth.yandex.ru/authorize";
const CLIENT_ID: &str = "97fe03033fa34407ac9bcf91d5afed5b";
const REDIRECT: &str = "music-application://desktop/oauth";

fn encode(value: &str) -> String {
    value.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
        out
    })
}

fn authorize_url(state: &str) -> String {
    format!(
        "{AUTHORIZE}?response_type=token&display=popup&scope=music:content&scope=music:read&scope=music:write&client_id={CLIENT_ID}&redirect_uri={}&state={state}&origin=music_desktop&language=ru",
        encode(REDIRECT)
    )
}

/// Токен из адреса возврата. Чужой state — не наш ответ.
fn parse_token(url: &str, state: &str) -> Option<String> {
    let fragment = url.split_once('#')?.1;
    let param = |name: &str| fragment.split('&').find_map(|pair| pair.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v));
    if param("state")? != state {
        return None;
    }
    param("access_token").filter(|t| !t.is_empty()).map(str::to_string)
}

/// Показывает окно входа и завершает процесс: 0 — токен сохранён, 1 — вход не удался.
pub fn run() -> ! {
    let state = format!("{:016x}", RandomState::new().build_hasher().finish());
    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Вход в Яндекс")
        .with_inner_size(LogicalSize::new(480.0, 720.0))
        .build(&event_loop)
        .expect("окно входа");
    let mut context = WebContext::new(Some(api::login_data_dir()));
    let expected = state.clone();
    let _webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(authorize_url(&state))
        .with_navigation_handler(move |url| {
            if !url.starts_with("music-application:") {
                return true;
            }
            let saved = parse_token(&url, &expected).is_some_and(|token| api::save_token(&token).is_ok());
            std::process::exit(if saved { 0 } else { 1 });
        })
        .build(&window)
        .expect("WebView2 для входа");
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            std::process::exit(1);
        }
    })
}

fn vk_host_allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
        return false;
    };
    let host = rest.split(['/', '?', '#', ':']).next().unwrap_or_default().to_ascii_lowercase();
    host == "vk.ru"
        || host.ends_with(".vk.ru")
        || host == "vk.com"
        || host.ends_with(".vk.com")
        || host == "vk.me"
        || host.ends_with(".vk.me")
}

/// Показывает окно входа ВКонтакте и завершает процесс: 0 — сессия сохранена, 1 — вход отменён.
pub fn run_vk() -> ! {
    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Вход ВКонтакте")
        .with_inner_size(LogicalSize::new(480.0, 720.0))
        .build(&event_loop)
        .expect("окно входа ВКонтакте");
    let vk_dir = api::data_dir().join("vk_login");
    let _ = std::fs::remove_dir_all(&vk_dir);
    let mut context = WebContext::new(Some(vk_dir));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url("https://m.vk.ru/")
        .with_navigation_handler(|url| vk_host_allowed(&url))
        .build(&window)
        .expect("WebView2 для входа ВКонтакте");
    let vk_urls = [
        "https://vk.ru/",
        "https://m.vk.ru/",
        "https://login.vk.ru/",
        "https://id.vk.ru/",
        "https://vk.com/",
        "https://m.vk.com/",
        "https://login.vk.com/",
        "https://id.vk.com/",
    ];
    let mut next_poll = Instant::now() + Duration::from_secs(1);
    let mut checking = false;
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::WaitUntil(next_poll);
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            std::process::exit(1);
        }
        if Instant::now() >= next_poll && !checking {
            next_poll = Instant::now() + Duration::from_millis(1200);
            let mut merged = BTreeMap::new();
            for base in vk_urls {
                if let Ok(cookies) = webview.cookies_for_url(base) {
                    for c in cookies {
                        if !c.value().is_empty() {
                            merged.insert(c.name().to_string(), c.value().to_string());
                        }
                    }
                }
            }
            let has_sid = merged.contains_key("remixsid")
                || merged.contains_key("remixdsid")
                || merged.contains_key("remixnsid");
            if has_sid {
                checking = true;
                let cookie_header: String = merged
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                if let Some(session) = crate::external::exchange_vk_web_token(&cookie_header) {
                    crate::external::save_vk_session(session);
                    std::process::exit(0);
                }
                checking = false;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_token_only_with_our_state() {
        let url = "music-application://desktop/oauth?language=ru#access_token=abc&token_type=bearer&expires_in=100&state=s1";
        assert_eq!(parse_token(url, "s1").as_deref(), Some("abc"));
        assert_eq!(parse_token(url, "s2"), None);
        assert_eq!(parse_token("music-application://desktop/oauth#error=access_denied&state=s1", "s1"), None);
    }

    #[test]
    fn url_encodes_redirect() {
        assert!(authorize_url("s").contains("redirect_uri=music-application%3A%2F%2Fdesktop%2Foauth&"));
    }
}
