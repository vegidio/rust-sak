//! Smoke tests that use rust-sak the way a downstream crate does.
//!
//! Everything else in the suite is an in-crate `#[cfg(test)]` module, which can reach private items and cannot tell
//! whether a name is actually exported. These can only see the public API, so they are what catches a re-export that
//! was dropped, a type that stopped being nameable from outside, or a feature that does not compile on its own.
//!
//! Each block is gated on its own feature, so this file is meaningful under any feature set — including none.

#[cfg(feature = "crypto")]
mod crypto {
    use rust_sak::crypto::{
        git_blob_sha1_bytes, git_blob_sha1_file, sha1_bytes, sha1_file, sha256_bytes, sha256_file, sha256_string,
        xxh3_bytes, xxh3_file, xxh3_string,
    };

    #[test]
    fn hashes_are_reachable_and_agree_across_input_kinds() {
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_string("abc"), expected);
        assert_eq!(sha256_bytes(b"abc"), expected);
        assert_eq!(xxh3_bytes(b"abc"), xxh3_string("abc"));

        let file = std::env::temp_dir().join(format!("rust_sak_api_crypto_{}", std::process::id()));
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(sha256_file(&file).unwrap(), expected);
        assert_eq!(xxh3_file(&file).unwrap(), xxh3_string("abc"));
        assert_eq!(sha1_file(&file).unwrap(), sha1_bytes(b"abc"));
        // `printf abc | git hash-object --stdin`.
        assert_eq!(
            git_blob_sha1_file(&file).unwrap(),
            "f2ba8f84ab5c1bce84a7b441cb1959cfc7093b7f"
        );
        assert_eq!(git_blob_sha1_bytes(b"abc"), git_blob_sha1_file(&file).unwrap());
        std::fs::remove_file(&file).unwrap();
    }
}

#[cfg(feature = "fs")]
mod fs {
    use rust_sak::fs::{
        ArchiveFormat, CopyOptions, ExtractOptions, ExtractProgress, FsError, ListOptions, copy_files, file_exists,
        list_path, mk_temp_dir, move_files, user_config_dir,
    };

    #[test]
    fn the_filesystem_helpers_round_trip() {
        let source = mk_temp_dir("api-source").unwrap();
        std::fs::write(source.path().join("keep.txt"), b"hello").unwrap();
        std::fs::write(source.path().join("drop.log"), b"noise").unwrap();
        assert!(file_exists(source.path().join("keep.txt")));

        let wanted = list_path(source.path(), &ListOptions::new().extension("txt")).unwrap();
        assert_eq!(wanted.len(), 1);

        let copied = mk_temp_dir("api-copied").unwrap();
        assert_eq!(
            copy_files(&wanted, copied.path(), &CopyOptions::new()).unwrap().files,
            1
        );

        let moved = mk_temp_dir("api-moved").unwrap();
        assert_eq!(move_files(wanted, moved.path(), &CopyOptions::new()).unwrap().files, 1);
    }

    #[test]
    fn the_hardening_errors_are_nameable_from_outside() {
        // `IllegalPath` carrying its reason is part of the contract, not an internal detail.
        let err = user_config_dir("my-app", "../../escape").unwrap_err();
        assert!(matches!(err, FsError::IllegalPath { .. }), "got {err:?}");

        assert_eq!(ArchiveFormat::from_path("photos.zip"), Some(ArchiveFormat::Zip));
        assert_eq!(ArchiveFormat::from_path("backup.TAR.XZ"), Some(ArchiveFormat::TarXz));
        assert_eq!(ArchiveFormat::from_path("notes.txt"), None);

        // The options builder is consuming, so this also checks it is usable without naming private types.
        let _ = ExtractOptions::new().max_entries(10).symlinks(false).file_mode(0o644);

        // The progress hook's argument has to be nameable and readable from outside the crate, or a caller cannot
        // write the callback at all.
        let _ = ExtractOptions::new().on_progress(|progress: &ExtractProgress| {
            let _ = (
                progress.entries,
                progress.bytes,
                progress.total_entries,
                progress.total_bytes,
            );
        });
    }
}

#[cfg(feature = "github")]
mod github {
    use rust_sak::github::{GithubError, Release, get_latest_release, is_outdated_release};

    #[test]
    fn the_release_api_is_nameable() {
        // Type-level only: awaiting these would reach the network.
        drop(get_latest_release("owner", "repo"));
        drop(is_outdated_release("owner", "repo", "1.0.0"));

        let release = Release {
            tag_name: "v1.2.0".into(),
            name: None,
            html_url: String::new(),
            published_at: None,
            prerelease: false,
            draft: false,
        };
        assert_eq!(release.tag_name, "v1.2.0");

        let _: fn(GithubError) -> String = |error| error.to_string();
    }
}

#[cfg(feature = "image")]
mod image {
    use rust_sak::image::{
        Cicp, EncodeOptions, Exif, ExifDirectory, ExifTag, GainMap, Hdr, ImageError, ImageFormat, Metadata,
        MetadataKind, decode_bytes, encode_file_with_gain_map, encode_file_with_metadata, encode_writer,
        encode_writer_with_gain_map, encode_writer_with_metadata, format_from_bytes, probe_bytes, read_gain_map_bytes,
        read_gain_map_file, read_metadata_bytes, read_metadata_file, rotate,
    };

    #[test]
    fn a_gain_map_round_trips_through_the_public_api() {
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(32, 32));
        // One gain for all channels, from 0 to 1, with every denominator 1.
        let mut metadata = vec![0, 0, 0, 0, 0x40];
        for number in [0u32, 1, 0, 1, 1, 0, 0] {
            metadata.extend([number.to_be_bytes(), 1u32.to_be_bytes()].concat());
        }
        let mut gain_map = GainMap::new(image::DynamicImage::new_luma8(16, 16), metadata);
        gain_map.alternate_cicp = Some(Cicp {
            primaries: 1,
            transfer: 16,
            matrix: 6,
            full_range: true,
        });

        let mut bytes = Vec::new();
        let none = Metadata::default();
        encode_writer_with_gain_map(&image, &mut bytes, ImageFormat::Jpeg, None, &none, &gain_map).unwrap();
        assert_eq!(probe_bytes(&bytes).unwrap().hdr, Some(Hdr::GainMap));
        assert_eq!(
            read_gain_map_bytes(&bytes).unwrap().unwrap().metadata,
            gain_map.metadata
        );

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("picture.heic");
        encode_file_with_gain_map(&image, &path, None, &none, &gain_map).unwrap();
        let read = read_gain_map_file(&path).unwrap().unwrap();
        assert_eq!(read.alternate_cicp, gain_map.alternate_cicp);

        assert!(!ImageFormat::Png.supports_gain_map());
        let err = encode_writer_with_gain_map(&image, &mut Vec::new(), ImageFormat::Png, None, &none, &gain_map);
        assert!(matches!(err, Err(ImageError::UnsupportedGainMap { .. })));
    }

    #[test]
    fn exif_is_edited_through_the_public_api() {
        let rating = ExifTag::new(ExifDirectory::Image, 0x4746);
        let mut exif = Exif::new();
        exif.set_text(ExifTag::SOFTWARE, "Editor").unwrap();
        exif.set_number(rating, 5).unwrap();

        let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 4));
        let metadata = Metadata::default().with_exif(exif);
        let mut bytes = Vec::new();
        encode_writer_with_metadata(&image, &mut bytes, ImageFormat::Jpeg, None, &metadata).unwrap();

        let mut exif = Exif::parse(read_metadata_bytes(&bytes).unwrap().exif.unwrap()).unwrap();
        assert_eq!(exif.text(ExifTag::SOFTWARE).as_deref(), Some("Editor"));
        assert_eq!(exif.number(rating), Some(5));
        assert!(exif.remove(rating) && !exif.contains(rating));

        let err = Exif::parse(*b"garbage").unwrap_err();
        assert!(matches!(
            err,
            ImageError::InvalidMetadata {
                kind: MetadataKind::Exif,
                ..
            }
        ));
    }

    #[test]
    fn metadata_round_trips_through_the_public_api() {
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 4));
        let metadata = Metadata::default().with_xmp("<x:xmpmeta/>");

        let mut bytes = Vec::new();
        encode_writer_with_metadata(&image, &mut bytes, ImageFormat::WebP, None, &metadata).unwrap();
        assert_eq!(read_metadata_bytes(&bytes).unwrap(), metadata);

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("picture.png");
        encode_file_with_metadata(&image, &path, None, &metadata).unwrap();
        assert_eq!(read_metadata_file(&path).unwrap(), metadata);

        // What a format cannot hold is a public, matchable error.
        let err = encode_writer_with_metadata(&image, &mut Vec::new(), ImageFormat::Bmp, None, &metadata).unwrap_err();
        assert!(matches!(
            err,
            ImageError::UnsupportedMetadata {
                format: ImageFormat::Bmp,
                kind: MetadataKind::Xmp
            }
        ));
    }

    #[test]
    fn a_png_round_trips_through_the_public_api() {
        let original = image::DynamicImage::ImageRgba8(image::RgbaImage::new(4, 4));

        let mut bytes = Vec::new();
        encode_writer(&original, &mut bytes, ImageFormat::Png, None).unwrap();

        assert_eq!(format_from_bytes(&bytes).unwrap(), ImageFormat::Png);
        assert_eq!(probe_bytes(&bytes).unwrap().width, 4);
        assert_eq!(decode_bytes(&bytes).unwrap().width(), 4);

        // A mismatch between the named format and the options is a public, matchable error.
        let err = encode_writer(
            &original,
            &mut Vec::new(),
            ImageFormat::Png,
            Some(EncodeOptions::Jpeg { quality: 80 }),
        )
        .unwrap_err();
        assert!(matches!(err, ImageError::FormatMismatch { .. }), "got {err:?}");
    }

    #[test]
    fn rotate_is_reachable_and_expands_the_canvas() {
        let original = image::DynamicImage::ImageRgb8(image::RgbImage::new(240, 120));
        let rotated = rotate(&original, 30.0);

        assert_eq!((rotated.width(), rotated.height()), (268, 224));
        // Rotating always yields alpha, so a downstream caller can name the promoted type.
        assert!(matches!(rotated, image::DynamicImage::ImageRgba8(_)));
    }
}

#[cfg(feature = "memo")]
mod memo {
    use std::time::Duration;

    use rust_sak::memo::{CacheOpts, KeyBuilder, Memo, key_from};

    #[test]
    fn a_value_is_computed_once_and_then_served_from_the_cache() {
        let memo = Memo::memory(CacheOpts::new()).unwrap();
        let ttl = Duration::from_secs(60);
        let mut calls = 0;

        for _ in 0..2 {
            let value: u32 = memo
                .get_or_compute("answer", ttl, || {
                    calls += 1;
                    Ok::<_, std::convert::Infallible>(42)
                })
                .unwrap();
            assert_eq!(value, 42);
        }

        assert_eq!(calls, 1, "the second call should have been served from the cache");
        assert!(memo.path().is_none());
    }

    #[test]
    fn keys_are_deterministic_and_order_sensitive() {
        assert_eq!(key_from(["a", "b"]), key_from(["a", "b"]));
        assert_ne!(key_from(["a", "b"]), key_from(["b", "a"]));
        assert_eq!(KeyBuilder::new().part("a").part(&1_u32).finish().len(), 64);
    }
}

#[cfg(feature = "memo-async")]
mod memo_async {
    use std::time::Duration;

    use rust_sak::memo::{CacheOpts, Memo};

    #[tokio::test]
    async fn the_async_variant_is_reachable() {
        let memo = Memo::memory(CacheOpts::new()).unwrap();
        let value: String = memo
            .get_or_compute_async("greeting", Duration::from_secs(60), || async {
                Ok::<_, std::convert::Infallible>("hello".to_owned())
            })
            .await
            .unwrap();

        assert_eq!(value, "hello");
    }
}

#[cfg(feature = "o11y")]
mod o11y {
    use std::sync::LazyLock;
    use std::time::Duration;

    use rust_sak::o11y::{
        self, Config, ConfigBuilder, Environment, Level, NO_HEADERS, O11yError, Signal, Value, log, metric, trace,
    };

    static ORDERS: LazyLock<metric::Counter> = LazyLock::new(|| metric::counter("orders_total"));
    static ORDER_VALUE: LazyLock<metric::Histogram> =
        LazyLock::new(|| metric::histogram("order_value_dollars").with_buckets(&[10.0, 50.0, 100.0, 500.0]));
    static QUEUE_DEPTH: LazyLock<metric::Gauge> = LazyLock::new(|| metric::gauge("queue_depth"));

    #[trace::instrument(skip(secret))]
    fn submit_to_processor(order_id: &str, secret: &str) -> Result<(), std::fmt::Error> {
        let _ = (order_id, secret);
        Ok(())
    }

    /// One test, because `init` succeeds once per process and this binary has its own copy of the statics.
    #[test]
    fn the_whole_surface_is_reachable_from_outside_the_crate() {
        // Instruments are touched before `init`, which is the shape the `LazyLock` pattern forces and must work.
        ORDERS.increment(1);
        ORDERS.add_with_tags(1, &[("region", "eu-west-1")]);
        ORDER_VALUE.record(129.5);
        QUEUE_DEPTH.set(12);

        assert_eq!(ORDERS.value(&[]), 1);
        assert_eq!(ORDERS.value(&[("region", "eu-west-1")]), 1);
        assert_eq!(ORDER_VALUE.count(&[]), 1);
        assert_eq!(ORDER_VALUE.sum(&[]), 129.5);
        assert_eq!(QUEUE_DEPTH.value(&[]), Some(12.0));

        assert!(!o11y::is_enabled());
        assert!(o11y::session_id().is_none());
        assert!(o11y::machine_id().is_none());

        let config: Config = Config::builder("http://127.0.0.1:1", [("Authorization", "Bearer secret")])
            .service_name("api-test")
            .service_version("1.2.3")
            .environment(Environment::Production)
            .min_level(Level::Debug)
            .flush_interval(Duration::from_millis(50))
            .max_batch_size(8)
            .max_buffered(64)
            .timeout(Duration::from_millis(200))
            .enabled(false)
            .geolocation(false)
            .on_export_error(|error| {
                // Naming the type here is the point: a caller has to be able to match on it.
                assert!(!matches!(error, O11yError::AlreadyInitialized));
            })
            .build();

        o11y::init(config).unwrap();

        // Disabled, so nothing leaves the process and every one of these is a no-op that must still compile.
        let _span = trace::span!("checkout", order_id = "ord_8812", attempt = 1u32);
        trace::current().set_attribute("region", "eu-west-1");
        trace::current().add_event("submitted to processor");

        log::debug!("cache lookup", hit = false);
        log::info!("order received", order_id = "ord_8812", amount = 129.5);
        log::warn!("large order flagged", threshold = 10_000.0);
        log::error!("payment failed", error = %std::fmt::Error);

        submit_to_processor("ord_8812", "hunter2").unwrap();

        // The runtime emit, span contexts and owned spans: the paths a bridge from another logging API takes.
        let fields: log::Fields = vec![(std::borrow::Cow::Borrowed("codec"), Value::from("avif"))];
        let context = trace::SpanContext::from_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
            .expect("a well-formed traceparent");
        assert_eq!(context.span_id_hex(), "00f067aa0ba902b7");
        assert!(
            trace::current().context().is_none(),
            "disabled, so the `checkout` guard never opened"
        );
        assert!(!trace::enabled(), "telemetry was disabled");

        log::emit(Level::Info, "encode.started", fields.clone());
        log::emit_in(context, Level::Warn, "encode.slow", Vec::new());

        let owned: trace::OwnedSpan = trace::start("encode", trace::Parent::Context(context), fields);
        assert_eq!(
            owned.context(),
            None,
            "a span started while tracing is off records nothing"
        );
        owned.set_attribute("threads", 8u32);
        owned.add_event_with("tile.done", Vec::new());
        owned.add_link(context);
        owned.set_error(&std::fmt::Error);
        owned.end();
        drop(trace::start("root", trace::Parent::Root, Vec::new()));
        drop(trace::start("current", trace::Parent::Current, Vec::new()));

        #[cfg(feature = "o11y-tracing")]
        {
            let _layer: o11y::tracing::TracingLayer = o11y::tracing::layer()
                .map_field(|_name, value| Some(value))
                .fold_spans(|metadata| metadata.target() == "ort");
        }

        o11y::renew_session();
        o11y::flush();
        o11y::shutdown();
        o11y::shutdown();

        // A second `init` is refused rather than silently reconfiguring.
        let refused = o11y::init(Config::builder("http://127.0.0.1:1", NO_HEADERS).build());
        assert!(matches!(refused, Err(O11yError::AlreadyInitialized)));

        // These are public because callers name them when assembling fields or handling export errors.
        assert!(matches!(Value::from(1_i64), Value::Int(1)));
        assert_eq!(Signal::Logs.path(), "/v1/logs");
        assert_eq!(Level::Info.severity_text(), "INFO");
        assert_eq!(Environment::Custom("staging".into()).to_string(), "staging");

        // `ConfigBuilder` is nameable, so a caller can build configuration behind their own helper.
        let _builder: ConfigBuilder = Config::builder("http://127.0.0.1:1", NO_HEADERS);
    }
}

#[cfg(feature = "sysinfo")]
mod sysinfo {
    use rust_sak::sysinfo::{
        CudaDevice, CudaInfo, VulkanDevice, VulkanDeviceType, cpu_info, cuda_info, gpu_info, memory_info,
        vulkan_devices,
    };

    #[test]
    fn the_probes_answer() {
        let cpu = cpu_info();
        assert!(cpu.cores >= 1);
        assert!(!cpu.name.is_empty());

        assert!(memory_info().total > 0);

        // An empty list is a legitimate answer (a headless VM); only a hard failure is not.
        let _ = gpu_info().expect("enumerating GPUs should not fail on a supported platform");

        // No CUDA driver is the normal answer on most runners.
        let _ = cuda_info();

        // Empty off Linux and on a runner without Vulkan, which is most of them.
        let _ = vulkan_devices();
    }

    #[test]
    fn the_cuda_types_can_be_built_from_outside() {
        // A consumer deciding whether its CUDA build can run needs to test that decision against constructed values.
        let cuda = CudaInfo {
            driver_version: (13, 0),
            devices: vec![CudaDevice {
                name: "NVIDIA GeForce GTX 1060".to_string(),
                compute_capability: (6, 1),
                total_memory: Some(6 << 30),
            }],
        };

        assert!(cuda.devices.iter().all(|device| device.compute_capability < (7, 5)));
    }

    #[test]
    fn the_vulkan_types_can_be_built_from_outside() {
        let device = VulkanDevice {
            name: "Intel(R) Graphics (BMG G21)".to_string(),
            device_type: VulkanDeviceType::DiscreteGpu,
            api_version: (1, 3, 290),
            device_local_memory: Some(12 << 30),
        };

        assert_eq!(device.device_type.as_str(), "discrete");
    }
}

#[cfg(feature = "fetch")]
mod fetch {
    use rust_sak::fetch::{DownloadMode, Fetch, ProxySettings, RequestOptions};

    #[test]
    fn the_builders_are_usable_from_outside() {
        // No request is made: this is about the public surface being nameable and composable.
        let _fetch = Fetch::new()
            .header("Accept", "application/json")
            .retries(2)
            .disable_http2(true)
            .read_timeout(std::time::Duration::from_secs(5))
            .connect_timeout(std::time::Duration::from_secs(5))
            .download_mode(DownloadMode::Overwrite);

        // The proxy settings must be nameable and composable from outside, not just settable.
        let _via_proxy = Fetch::new().proxy(
            ProxySettings::new("http://proxy.example.com:3128")
                .basic_auth("user", "secret")
                .no_proxy("localhost"),
        );
        let _direct = Fetch::new().no_proxy();

        let _options = RequestOptions::new()
            .method(reqwest::Method::POST)
            .query("page", "2")
            .retry_non_idempotent(true)
            .resume_key("sha256:5cafbaae")
            .body(serde_json::json!({ "ok": true }));
    }
}

#[cfg(feature = "image-raw")]
mod image_raw {
    use rust_sak::image::{
        ImageError, RawFormat, RawImageInfo, decode_raw_bytes, decode_raw_file, is_raw_bytes, probe_raw_bytes,
        probe_raw_file,
    };

    #[test]
    fn the_raw_surface_is_reachable_from_outside_the_crate() {
        // Names only — the in-crate suite is what exercises the behaviour. What this catches is a `pub use` that was
        // never added, or a type that cannot be spelled from a downstream crate because a field's type is private.
        assert_eq!(RawFormat::from_extension("NEF"), Some(RawFormat::Nef));
        assert_eq!(RawFormat::from_path("/pictures/a.cr3"), Some(RawFormat::Cr3));
        assert_eq!(RawFormat::Dng.extension(), "dng");
        assert_eq!(RawFormat::from_magic(b"not raw"), None);
        assert!(!is_raw_bytes(b"not raw"));

        // A caller must be able to construct and read the info struct, not just receive one.
        let info = RawImageInfo {
            format: Some(RawFormat::Dng),
            width: 4,
            height: 4,
            bit_depth: None,
            make: String::new(),
            model: String::new(),
            is_dng: true,
        };
        assert_eq!(info.width, 4);

        // And the entry points, including that the RAW-specific error variants are nameable and matchable.
        assert!(matches!(decode_raw_bytes(b"not raw"), Err(ImageError::NotRaw)));
        assert!(matches!(probe_raw_bytes(b"not raw"), Err(ImageError::NotRaw)));
        assert!(matches!(
            decode_raw_file("/tmp/x.png"),
            Err(ImageError::UnknownExtension)
        ));
        assert!(matches!(
            probe_raw_file("/tmp/x.png"),
            Err(ImageError::UnknownExtension)
        ));
    }
}

#[cfg(feature = "tui")]
mod tui {
    use std::time::Duration;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::text::Line;
    use ratatui::widgets::Widget;
    use rust_sak::tui::{AnimatedProgress, GradientBar, Live, LiveLine, ProgressLine, Spring, Target, format_eta};

    #[test]
    fn the_widgets_render_from_outside() {
        let area = Rect::new(0, 0, 80, 1);
        let mut buf = Buffer::empty(area);
        ProgressLine {
            label: "Upscale",
            fraction: 0.5,
            position: 0.5,
            eta: Some(None),
            ..ProgressLine::default()
        }
        .render(area, &mut buf);
        GradientBar {
            position: 1.0,
            color: false,
        }
        .render(area, &mut buf);

        let mut spring = Spring::default();
        spring.target = 1.0;
        spring.step();
        assert!(spring.position > 0.0);
        assert_eq!(format_eta(Some(Duration::from_secs(65))), "1m5s");
    }

    #[test]
    fn a_caller_can_draw_a_line_of_its_own() {
        // Both shipped lines, and a third one written outside the crate, satisfy what `Live` needs.
        struct Blank;
        impl LiveLine for Blank {
            fn render(&mut self, _: Rect, _: &mut Buffer) {}
        }
        fn is_live_line<L: LiveLine>(_: &L) {}

        is_live_line(&Blank);
        is_live_line(&AnimatedProgress::new("Upscale"));
        is_live_line(&Line::from("Downloading"));
    }

    #[test]
    fn a_session_needs_a_terminal() {
        // Under the test harness stdout is captured, so it is not one; the error is what a caller checks for.
        if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
            let err = Live::start(Target::Stdout, Line::from("x"), || {}).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        }
    }
}

#[cfg(feature = "ai")]
mod ai {
    use rust_sak::ai::gpu::{GpuRefusal, GpuRequirement, check_with, meets_with};
    use rust_sak::ai::hf::{Hash, HfError, Hub, RemoteFile};
    use rust_sak::ai::{
        Dependency, Event, Failure, Files, Folder, FolderError, InstallError, Kind, Listing, LoadError, LoadOptions,
        Outcome, Phase, Plan, Planned, Select, Source, SourceError, State, Trust, asset_for, dirs, environment,
        files_present, install_files, is_present, load_with, runtime_library,
    };

    #[test]
    fn the_file_installer_is_reachable() {
        let folder = Folder::parse("https://huggingface.co/vegidio/open-photo-ai/tree/main/models").unwrap();
        assert_eq!(folder.path(), "models");
        assert!(Folder::parse("https://example.com").is_err_and(|error: FolderError| !error.url.is_empty()));
        let root = rust_sak::fs::mk_temp_dir("api-ai-files").unwrap();
        let files = Files {
            name: "up_kyoto_4x_fp32".to_owned().into(),
            folder,
            select: Select::Prefix("up_kyoto_4x_fp32.onnx".into()),
            dir: root.path().join("models/up_kyoto_4x_fp32"),
            derived: vec![root.path().join("engines/up_kyoto_4x_fp32")],
            trust: Trust::default(),
        };
        assert_eq!(files.trust, Trust::Published);
        assert!(!files_present(&files));
        let _: Option<Listing> = None;
        let _ = Listing::read_with;
        let _ = Listing::hub;
        drop(install_files(&files, None, |_: Event| {}));
        let _ = [
            Outcome::Installed,
            Outcome::Current,
            Outcome::Adopted,
            Outcome::Offline,
            Outcome::Trusted,
        ];
        let _ = [Failure::NotListed, Failure::Unlisted];
    }

    #[test]
    fn the_installer_is_reachable_and_names_nothing_of_its_own() {
        let source = Source::parse("https://huggingface.co/vegidio/general/tree/main/deps/cuda/13.3.0").unwrap();
        let cuda = Dependency::libraries("NVIDIA CUDA", source.clone());
        assert_eq!(cuda.kind, Kind::Libraries);
        let root = rust_sak::fs::mk_temp_dir("api-ai").unwrap();
        assert_eq!(dirs::dir_for(root.path(), &source), root.path().join("cuda/13.3.0"));
        assert!(!is_present(root.path(), &cuda));
        assert_eq!(runtime_library(root.path()), None);
        assert!(matches!(
            rust_sak::ai::load(root.path()),
            Err(LoadError::NotInstalled { .. })
        ));
        assert!(Source::parse("https://example.com").is_err_and(|error: SourceError| !error.url.is_empty()));

        let listing = [RemoteFile {
            path: "deps/cuda/13.3.0/cuda_linux_x64.7z".into(),
            size: 1,
            hash: Hash::Sha256("aa".into()),
        }];
        assert!(asset_for(&listing, "linux", "x86_64").is_some());
        assert_eq!(
            Hub::new("vegidio/general").url("c", "a/b"),
            "https://huggingface.co/vegidio/general/resolve/c/a/b"
        );
        assert!(HfError::Network.is_unreachable());
        let requirement = GpuRequirement {
            min_driver: (13, 0),
            min_compute: (7, 5),
        };
        assert!(!meets_with(&[], None, &requirement));
        assert_eq!(check_with(&[], None, &requirement), Err(GpuRefusal::NoAdapter));

        assert!(matches!(
            load_with(
                root.path(),
                &LoadOptions {
                    name: "api",
                    ..LoadOptions::default()
                }
            ),
            Err(LoadError::NotInstalled { .. })
        ));
        assert!(environment().is_none());
        let _: Option<Plan> = None;
        let _ = Planned {
            name: "NVIDIA CUDA",
            state: State::Missing,
            size: 1,
        };

        let error = InstallError {
            dependency: "NVIDIA CUDA".into(),
            failure: Failure::Damaged {
                path: "deps/cuda/13.3.0/cuda_linux_x64.7z".into(),
                expected: "aa".into(),
                actual: "bb".into(),
            },
        };
        assert!(error.to_string().starts_with("could not install NVIDIA CUDA"));
        let _ = Event::Verifying {
            dependency: "NVIDIA CUDA".into(),
        };
        let _ = Event::Current {
            dependency: "NVIDIA CUDA".into(),
        };
        let _ = Event::Progress {
            dependency: "NVIDIA CUDA".into(),
            phase: Phase::Download,
            bytes: 0,
            total: 1,
            fraction: 0.0,
        };
    }

    #[test]
    fn sessions_are_reachable_with_the_pinned_ort() {
        use std::path::Path;

        use rust_sak::ai::{
            AUTO_ORDER, Built, CachePaths, CoreMlComputeUnits, CoreMlSpecialization, ExecutionMode, ExecutionProvider,
            RungError, SessionError, SessionRequest, Supported, Tuning, UnknownProvider, build, ladder, libpath,
            provider_options, session, trt_workspace_bytes,
        };

        let bare = Supported {
            cpu: true,
            coreml: false,
            cuda: false,
            tensorrt: false,
            webgpu: false,
        };
        assert_eq!(
            ladder(&[ExecutionProvider::Auto], bare),
            [Vec::<ExecutionProvider>::new()]
        );
        assert_eq!(AUTO_ORDER[0], ExecutionProvider::TensorRt);
        assert!(
            "metal"
                .parse::<ExecutionProvider>()
                .is_err_and(|error: UnknownProvider| error.name == "metal")
        );

        let tuning = Tuning {
            coreml_compute_units: CoreMlComputeUnits::CpuAndGpu,
            coreml_specialization: CoreMlSpecialization::FastPrediction,
            execution_mode: ExecutionMode::Sequential,
            ..Tuning::default()
        };
        let paths = CachePaths::under(Path::new("/cache"));
        assert_eq!(
            provider_options(ExecutionProvider::CoreMl, &tuning, &paths, None)["MLComputeUnits"],
            "CPUAndGPU"
        );
        assert_eq!(trt_workspace_bytes(None), 4 << 30);
        assert!(!libpath::search_path(&[Path::new("/a").into()], None).is_empty());

        // The runtime is not loaded in this binary, so every rung fails, the CPU's last.
        let request = SessionRequest {
            model: Path::new("/nowhere/model.onnx"),
            providers: &[ExecutionProvider::Cpu],
            supported: bare,
            tuning: &tuning,
            cache: &paths,
        };
        let result: Result<Built, SessionError> = session(&request);
        assert!(result.is_err_and(|error| error.model == Path::new("/nowhere/model.onnx")));
        let rung: Result<rust_sak::ai::ort::session::Session, RungError> = build(&request, &[]);
        assert!(rung.is_err_and(|error| error.providers.is_empty() && !error.out_of_memory));
        let _: Option<rust_sak::ai::ort::session::Session> = None;
    }
}
