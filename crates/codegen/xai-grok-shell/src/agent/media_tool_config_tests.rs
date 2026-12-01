use pretty_assertions::assert_eq;
use xai_grok_tools::implementations::grok_build::image_gen::ImageGenConfig;
use xai_grok_tools::implementations::grok_build::video_gen::VideoGenConfig;

use super::{MediaToolCredentials, image_gen_config, load_media_tool_config, video_gen_config};

fn config(toml: &str) -> super::Config {
    load_media_tool_config(&toml::from_str(toml).unwrap(), None).unwrap()
}

fn credentials(static_bearer: Option<&str>) -> MediaToolCredentials {
    MediaToolCredentials {
        static_bearer: static_bearer.map(str::to_owned),
        tier_restricted: false,
    }
}

#[test]
fn disabled_by_default_and_for_non_xai_endpoints() {
    let default_cfg = config("");
    assert!(matches!(
        image_gen_config(&default_cfg, &credentials(Some("xai-key"))),
        ImageGenConfig::Disabled
    ));
    assert!(matches!(
        video_gen_config(&default_cfg, &credentials(Some("xai-key"))),
        VideoGenConfig::Disabled
    ));

    let local_opted_in = config(
        "[endpoints]\nxai_api_base_url = \"http://127.0.0.1:8080/v1\"\n[features]\nimage_gen = true\nvideo_gen = true\n",
    );
    assert!(matches!(
        image_gen_config(&local_opted_in, &credentials(Some("xai-key"))),
        ImageGenConfig::Disabled
    ));
    assert!(matches!(
        video_gen_config(&local_opted_in, &credentials(Some("xai-key"))),
        VideoGenConfig::Disabled
    ));
}

#[test]
fn the_static_bearer_is_the_configured_key_and_nothing_else() {
    let cfg = config(
        "[endpoints]\nxai_api_base_url = \"https://api.x.ai/v1\"\n[features]\nimage_gen = true\n",
    );

    let ImageGenConfig::Enabled {
        api_key, base_url, ..
    } = image_gen_config(&cfg, &credentials(None))
    else {
        panic!("image tools are enabled when opted in against api.x.ai");
    };
    assert_eq!(None, api_key);
    assert_eq!("https://api.x.ai/v1", base_url);

    let ImageGenConfig::Enabled { api_key, .. } =
        image_gen_config(&cfg, &credentials(Some("xai-key")))
    else {
        panic!("image tools are enabled when opted in against api.x.ai");
    };
    assert_eq!(Some("xai-key".to_owned()), api_key);
}

/// Runtime resolution is what computes the ZDR guard; a host that skipped it would let a ZDR customer's
/// video download locally.
#[test]
fn a_zdr_config_without_a_bucket_restricts_video_on_every_host() {
    let cfg = config(
        "[endpoints]\nxai_api_base_url = \"https://api.x.ai/v1\"\n[features]\nvideo_gen = true\n[tools]\ndisable_zdr_incompatible_tools = true\n",
    );

    let VideoGenConfig::Enabled {
        zdr_restricted,
        zdr_video_output_s3,
        ..
    } = video_gen_config(&cfg, &credentials(None))
    else {
        panic!("video stays advertised under ZDR so the call can explain itself");
    };
    assert!(zdr_restricted);
    assert!(zdr_video_output_s3.is_none());
}

/// When S3 presigning is unavailable in this build, even a valid `[tools.zdr_video_output_s3]`
/// bucket must keep ZDR video generation restricted so capability resolution does not advertise a
/// path that always fails in the presigner.
#[test]
fn a_zdr_config_with_s3_bucket_stays_restricted_when_presign_unsupported() {
    let cfg = config(
        r#"
[endpoints]
xai_api_base_url = "https://api.x.ai/v1"

[features]
video_gen = true

[tools]
disable_zdr_incompatible_tools = true

[tools.zdr_video_output_s3]
bucket = "team-videos"
endpoint = "https://s3.example.com"
region = "us-east-1"

[tools.zdr_video_output_s3.read_write]
access_key_id = "AKIA..."
secret_access_key = "secret"
"#,
    );

    let VideoGenConfig::Enabled {
        zdr_restricted,
        zdr_video_output_s3,
        ..
    } = video_gen_config(&cfg, &credentials(None))
    else {
        panic!("video stays advertised under ZDR so the call can explain itself");
    };
    if xai_grok_tools::implementations::grok_build::video_gen::ZDR_S3_PRESIGN_SUPPORTED {
        assert!(!zdr_restricted);
        assert!(zdr_video_output_s3.is_some());
    } else {
        assert!(zdr_restricted);
        assert!(zdr_video_output_s3.is_none());
    }
}

#[test]
fn media_headers_identify_build_traffic() {
    let cfg = config(
        "[endpoints]\nxai_api_base_url = \"https://api.x.ai/v1\"\n[features]\nimage_gen = true\n",
    );
    let ImageGenConfig::Enabled { extra_headers, .. } = image_gen_config(&cfg, &credentials(None))
    else {
        panic!("image tools are enabled when opted in against api.x.ai");
    };
    assert!(extra_headers.contains_key("x-grok-client-identifier"));
    assert!(extra_headers.contains_key("x-grok-client-version"));
    assert!(
        extra_headers
            .get("user-agent")
            .is_some_and(|agent| agent.starts_with("xai-grok-build/")),
        "{extra_headers:?}"
    );
}
