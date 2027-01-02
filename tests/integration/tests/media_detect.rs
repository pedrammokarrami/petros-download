//! Detection test: when a real yt-dlp is installed (as in the `media` CI job),
//! the engine's default registry must include the media adapter. Without the
//! binary on PATH the registry quietly falls back to plain HTTP.

use ude_net::NetConfig;
use ude_protocols::ProtocolRegistry;

#[test]
fn registers_the_media_adapter_when_a_real_yt_dlp_is_installed() {
    let installed = std::process::Command::new("yt-dlp")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);

    let registry = ProtocolRegistry::default_adapters(NetConfig::local_first()).unwrap();
    let names = registry.adapter_names();
    if installed {
        assert!(
            names.contains(&"media"),
            "yt-dlp is installed but the media adapter was not registered: {names:?}"
        );
    } else {
        assert!(
            !names.contains(&"media"),
            "yt-dlp is not installed yet the media adapter was registered: {names:?}"
        );
    }
}
