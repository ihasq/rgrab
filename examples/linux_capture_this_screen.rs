#[cfg(target_os = "linux")]
mod linux {
    use std::{
        cmp, env,
        error::Error,
        ffi::OsString,
        fs::{self, File, OpenOptions},
        io::{self, BufWriter, Read, Seek, SeekFrom},
        os::fd::AsFd,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use ashpd::desktop::screenshot::{AvailableTargets, Screenshot};
    use wayland_client::{
        delegate_noop,
        protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool},
        Connection as WaylandConnection, Dispatch, QueueHandle, WEnum,
    };
    use wayland_protocols::ext::{
        image_capture_source::v1::client::{
            ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1,
        },
        image_copy_capture::v1::client::{
            ext_image_copy_capture_frame_v1, ext_image_copy_capture_manager_v1,
            ext_image_copy_capture_session_v1,
        },
    };
    use x11rb::{
        connection::Connection,
        protocol::xproto::{
            ConnectionExt, ImageFormat, ImageOrder, MapState, Screen, Visualid, Visualtype, Window,
        },
        rust_connection::RustConnection,
    };

    #[derive(Clone, Copy, Debug)]
    struct X11CaptureTarget {
        window: Window,
        width: u16,
        height: u16,
        depth: u8,
        visual_id: Visualid,
    }

    pub async fn run() -> Result<(), Box<dyn Error>> {
        let output_path = output_path_from_args();
        let mut failures = Vec::new();
        let method = match capture_with_wayland_ext_image_copy(&output_path) {
            Ok(method) => method,
            Err(wayland_error) => {
                failures.push(format!("Wayland ext-image-copy-capture: {wayland_error}"));
                match capture_with_portal(&output_path).await {
                    Ok(method) => method,
                    Err(portal_error) => {
                        failures.push(format!("xdg-desktop-portal: {portal_error}"));
                        match capture_with_x11(&output_path) {
                            Ok(method) => method,
                            Err(x11_error) => {
                                failures.push(format!("X11: {x11_error}"));
                                return Err(io::Error::new(
                                    io::ErrorKind::Other,
                                    unavailable_error(&failures),
                                )
                                .into());
                            }
                        }
                    }
                }
            }
        };

        let bytes = fs::metadata(&output_path)?.len();
        println!(
            "Captured current screen via {method}: {} ({} bytes)",
            output_path.display(),
            bytes
        );
        Ok(())
    }

    fn unavailable_error(failures: &[String]) -> String {
        let mut message =
            "No current-screen capture backend succeeded in this session.".to_string();
        for failure in failures {
            message.push_str("\n  - ");
            message.push_str(failure);
        }
        if env::var_os("WAYLAND_DISPLAY").is_some() {
            message.push_str(
                "\nWayland screen capture requires xdg-desktop-portal or a compositor screencopy protocol.",
            );
        }
        if env::var_os("DISPLAY").is_none() {
            message.push_str("\nDISPLAY is not set, so the X11 fallback is unavailable.");
        }
        message
    }

    #[derive(Clone, Debug)]
    struct WaylandGlobal {
        interface: String,
        version: u32,
    }

    #[derive(Default)]
    struct WaylandCaptureState {
        globals: Vec<WaylandGlobal>,
        shm: Option<wl_shm::WlShm>,
        outputs: Vec<wl_output::WlOutput>,
        output_source_manager: Option<
            ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        >,
        copy_capture_manager:
            Option<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
        capture_width: Option<u32>,
        capture_height: Option<u32>,
        capture_shm_formats: Vec<wl_shm::Format>,
        capture_dmabuf_formats: Vec<u32>,
        constraints_done: bool,
        session_stopped: bool,
        frame_result: Option<Result<(), String>>,
    }

    fn capture_with_wayland_ext_image_copy(
        output_path: &Path,
    ) -> Result<&'static str, Box<dyn Error>> {
        if env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err("WAYLAND_DISPLAY is not set".into());
        }

        let connection = WaylandConnection::connect_to_env()?;
        let mut event_queue = connection.new_event_queue();
        let queue_handle = event_queue.handle();
        let display = connection.display();
        let _registry = display.get_registry(&queue_handle, ());

        let mut state = WaylandCaptureState::default();
        event_queue.roundtrip(&mut state)?;

        if let Some(missing) = state.missing_ext_image_copy_global() {
            return Err(format!("{missing}; {}", state.wayland_global_summary()).into());
        }

        let output = state.outputs[0].clone();
        let source_manager = state.output_source_manager.as_ref().unwrap();
        let copy_manager = state.copy_capture_manager.as_ref().unwrap();
        let source = source_manager.create_source(&output, &queue_handle, ());
        let session = copy_manager.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &queue_handle,
            (),
        );

        while !state.constraints_done && !state.session_stopped {
            event_queue.blocking_dispatch(&mut state)?;
        }
        if state.session_stopped {
            return Err("capture session stopped before buffer constraints were delivered".into());
        }

        let width = state
            .capture_width
            .ok_or("capture session did not advertise a buffer width")?;
        let height = state
            .capture_height
            .ok_or("capture session did not advertise a buffer height")?;
        let shm_format = pick_wayland_capture_shm_format(&state.capture_shm_formats)
            .ok_or_else(|| state.no_wayland_shm_format_error())?;
        let stride = width
            .checked_mul(4)
            .ok_or("Wayland capture stride overflow")?;
        let buffer_size = stride
            .checked_mul(height)
            .ok_or("Wayland capture buffer size overflow")?;
        let buffer_size_i32 =
            i32::try_from(buffer_size).map_err(|_| "Wayland capture buffer is too large")?;
        let width_i32 = i32::try_from(width).map_err(|_| "Wayland capture width is too large")?;
        let height_i32 =
            i32::try_from(height).map_err(|_| "Wayland capture height is too large")?;
        let stride_i32 =
            i32::try_from(stride).map_err(|_| "Wayland capture stride is too large")?;

        let mut shm_file = create_unlinked_temp_file(buffer_size as u64)?;
        let shm = state.shm.as_ref().unwrap();
        let pool = shm.create_pool(shm_file.as_fd(), buffer_size_i32, &queue_handle, ());
        let buffer = pool.create_buffer(
            0,
            width_i32,
            height_i32,
            stride_i32,
            shm_format,
            &queue_handle,
            (),
        );

        let frame = session.create_frame(&queue_handle, ());
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, width_i32, height_i32);
        frame.capture();

        while state.frame_result.is_none() && !state.session_stopped {
            event_queue.blocking_dispatch(&mut state)?;
        }
        match state.frame_result.take() {
            Some(Ok(())) => {}
            Some(Err(error)) => return Err(error.into()),
            None => {
                return Err(
                    "capture session stopped before the requested frame became ready".into(),
                )
            }
        }

        shm_file.seek(SeekFrom::Start(0))?;
        let mut captured = vec![0; buffer_size as usize];
        shm_file.read_exact(&mut captured)?;
        let rgba = wayland_shm_to_rgba(
            &captured,
            width as usize,
            height as usize,
            stride as usize,
            shm_format,
        )?;
        write_png(output_path, width, height, &rgba)?;
        Ok("Wayland ext-image-copy-capture wl_shm")
    }

    impl WaylandCaptureState {
        fn missing_ext_image_copy_global(&self) -> Option<String> {
            let mut missing = Vec::new();
            if self.shm.is_none() {
                missing.push("wl_shm");
            }
            if self.outputs.is_empty() {
                missing.push("wl_output");
            }
            if self.output_source_manager.is_none() {
                missing.push("ext_output_image_capture_source_manager_v1");
            }
            if self.copy_capture_manager.is_none() {
                missing.push("ext_image_copy_capture_manager_v1");
            }
            if missing.is_empty() {
                None
            } else {
                Some(format!("missing Wayland globals: {}", missing.join(", ")))
            }
        }

        fn wayland_global_summary(&self) -> String {
            let mut globals = self
                .globals
                .iter()
                .filter(|global| {
                    let interface = global.interface.as_str();
                    interface.contains("capture")
                        || interface.contains("screencopy")
                        || interface.contains("dmabuf")
                        || interface.contains("drm")
                        || interface.contains("zcr")
                        || interface.contains("aura")
                        || interface == "wl_output"
                        || interface == "wl_shm"
                })
                .map(|global| format!("{}@{}", global.interface, global.version))
                .collect::<Vec<_>>();
            globals.sort();
            globals.dedup();
            let has_remote_shell = self.globals.iter().any(|global| {
                global.interface == "zcr_remote_shell_v1"
                    || global.interface == "zcr_remote_shell_v2"
            });
            let has_linux_dmabuf = self
                .globals
                .iter()
                .any(|global| global.interface == "zwp_linux_dmabuf_v1");
            if globals.is_empty() {
                "no capture-related Wayland globals advertised".to_string()
            } else {
                let mut summary =
                    format!("capture-related Wayland globals: {}", globals.join(", "));
                if has_remote_shell {
                    summary.push_str(
                        "; zcr_remote_shell is present but only manages client surfaces/outputs",
                    );
                }
                if has_linux_dmabuf {
                    summary.push_str(
                        "; zwp_linux_dmabuf_v1 imports client buffers but does not capture outputs",
                    );
                }
                summary
            }
        }

        fn no_wayland_shm_format_error(&self) -> String {
            let mut dmabuf_formats = self
                .capture_dmabuf_formats
                .iter()
                .map(|format| drm_fourcc_to_string(*format))
                .collect::<Vec<_>>();
            dmabuf_formats.sort();
            dmabuf_formats.dedup();
            if dmabuf_formats.is_empty() {
                "capture session did not advertise a supported wl_shm format".to_string()
            } else {
                format!(
                    "capture session did not advertise a supported wl_shm format; dma-buf formats were advertised instead: {}",
                    dmabuf_formats.join(", ")
                )
            }
        }
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for WaylandCaptureState {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &WaylandConnection,
            queue_handle: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                state.globals.push(WaylandGlobal {
                    interface: interface.clone(),
                    version,
                });
                match interface.as_str() {
                    "wl_shm" => {
                        state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(
                            name,
                            version.min(1),
                            queue_handle,
                            (),
                        ));
                    }
                    "wl_output" => {
                        let output = registry.bind::<wl_output::WlOutput, _, _>(
                            name,
                            version.min(3),
                            queue_handle,
                            (),
                        );
                        state.outputs.push(output);
                    }
                    "ext_output_image_capture_source_manager_v1" => {
                        state.output_source_manager = Some(registry.bind::<
                            ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
                            _,
                            _,
                        >(
                            name,
                            version.min(1),
                            queue_handle,
                            (),
                        ));
                    }
                    "ext_image_copy_capture_manager_v1" => {
                        state.copy_capture_manager = Some(registry.bind::<
                            ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
                            _,
                            _,
                        >(
                            name,
                            version.min(1),
                            queue_handle,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_shm::WlShm, ()> for WaylandCaptureState {
        fn event(
            state: &mut Self,
            _: &wl_shm::WlShm,
            event: wl_shm::Event,
            _: &(),
            _: &WaylandConnection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_shm::Event::Format {
                format: WEnum::Value(format),
            } = event
            {
                if !state.capture_shm_formats.contains(&format) {
                    state.capture_shm_formats.push(format);
                }
            }
        }
    }

    impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()>
        for WaylandCaptureState
    {
        fn event(
            state: &mut Self,
            _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
            event: ext_image_copy_capture_session_v1::Event,
            _: &(),
            _: &WaylandConnection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                    state.capture_width = Some(width);
                    state.capture_height = Some(height);
                }
                ext_image_copy_capture_session_v1::Event::ShmFormat {
                    format: WEnum::Value(format),
                } => {
                    if !state.capture_shm_formats.contains(&format) {
                        state.capture_shm_formats.push(format);
                    }
                }
                ext_image_copy_capture_session_v1::Event::DmabufFormat { format, .. } => {
                    if !state.capture_dmabuf_formats.contains(&format) {
                        state.capture_dmabuf_formats.push(format);
                    }
                }
                ext_image_copy_capture_session_v1::Event::Done => {
                    state.constraints_done = true;
                }
                ext_image_copy_capture_session_v1::Event::Stopped => {
                    state.session_stopped = true;
                }
                _ => {}
            }
        }
    }

    impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, ()>
        for WaylandCaptureState
    {
        fn event(
            state: &mut Self,
            frame: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
            event: ext_image_copy_capture_frame_v1::Event,
            _: &(),
            _: &WaylandConnection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_image_copy_capture_frame_v1::Event::Ready => {
                    state.frame_result = Some(Ok(()));
                    frame.destroy();
                }
                ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                    state.frame_result =
                        Some(Err(format!("Wayland capture frame failed: {reason:?}")));
                    frame.destroy();
                }
                _ => {}
            }
        }
    }

    delegate_noop!(WaylandCaptureState: ignore wl_output::WlOutput);
    delegate_noop!(WaylandCaptureState: ignore wl_buffer::WlBuffer);
    delegate_noop!(WaylandCaptureState: wl_shm_pool::WlShmPool);
    delegate_noop!(WaylandCaptureState: ext_image_capture_source_v1::ExtImageCaptureSourceV1);
    delegate_noop!(WaylandCaptureState: ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1);
    delegate_noop!(WaylandCaptureState: ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1);

    fn pick_wayland_capture_shm_format(formats: &[wl_shm::Format]) -> Option<wl_shm::Format> {
        [
            wl_shm::Format::Argb8888,
            wl_shm::Format::Xrgb8888,
            wl_shm::Format::Abgr8888,
            wl_shm::Format::Xbgr8888,
        ]
        .into_iter()
        .find(|format| formats.contains(format))
    }

    fn create_unlinked_temp_file(size: u64) -> Result<File, Box<dyn Error>> {
        let directory = env::temp_dir();
        let pid = std::process::id();
        for attempt in 0..100u32 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = directory.join(format!(
                "rgrab-wayland-capture-{pid}-{nanos}-{attempt}.shm"
            ));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    file.set_len(size)?;
                    let _ = fs::remove_file(&path);
                    return Ok(file);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err("failed to create a temporary Wayland shm file".into())
    }

    fn wayland_shm_to_rgba(
        data: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        format: wl_shm::Format,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let required = stride
            .checked_mul(height)
            .ok_or("Wayland shm image size overflow")?;
        if data.len() < required {
            return Err(format!(
                "Wayland shm image buffer too small: got {}, need {required}",
                data.len()
            )
            .into());
        }

        let mut rgba = vec![0; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let source_offset = y * stride + x * 4;
                let pixel = u32::from_le_bytes([
                    data[source_offset],
                    data[source_offset + 1],
                    data[source_offset + 2],
                    data[source_offset + 3],
                ]);
                let destination_offset = (y * width + x) * 4;
                match format {
                    wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => {
                        rgba[destination_offset] = ((pixel >> 16) & 0xff) as u8;
                        rgba[destination_offset + 1] = ((pixel >> 8) & 0xff) as u8;
                        rgba[destination_offset + 2] = (pixel & 0xff) as u8;
                        rgba[destination_offset + 3] = if format == wl_shm::Format::Argb8888 {
                            ((pixel >> 24) & 0xff) as u8
                        } else {
                            255
                        };
                    }
                    wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => {
                        rgba[destination_offset] = (pixel & 0xff) as u8;
                        rgba[destination_offset + 1] = ((pixel >> 8) & 0xff) as u8;
                        rgba[destination_offset + 2] = ((pixel >> 16) & 0xff) as u8;
                        rgba[destination_offset + 3] = if format == wl_shm::Format::Abgr8888 {
                            ((pixel >> 24) & 0xff) as u8
                        } else {
                            255
                        };
                    }
                    _ => return Err(format!("Unsupported Wayland shm format: {format:?}").into()),
                }
            }
        }
        Ok(rgba)
    }

    fn drm_fourcc_to_string(format: u32) -> String {
        let bytes = format.to_le_bytes();
        if bytes
            .iter()
            .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
        {
            format!(
                "{}{}{}{}",
                bytes[0] as char, bytes[1] as char, bytes[2] as char, bytes[3] as char
            )
        } else {
            format!("0x{format:08x}")
        }
    }

    async fn capture_with_portal(output_path: &Path) -> Result<&'static str, Box<dyn Error>> {
        let response = Screenshot::request()
            .modal(true)
            .interactive(false)
            .target(AvailableTargets::Screen)
            .send()
            .await?
            .response()?;

        let source_path = file_uri_to_path(response.uri().as_str())?;
        copy_screenshot(&source_path, &output_path)?;
        Ok("xdg-desktop-portal")
    }

    fn capture_with_x11(output_path: &Path) -> Result<&'static str, Box<dyn Error>> {
        let (connection, screen_number) = RustConnection::connect(None)?;
        let setup = connection.setup();
        let screen = &setup.roots[screen_number];
        let geometry = connection.get_geometry(screen.root)?.reply()?;
        let root_target = X11CaptureTarget {
            window: screen.root,
            width: geometry.width,
            height: geometry.height,
            depth: geometry.depth,
            visual_id: screen.root_visual,
        };

        match capture_x11_target(&connection, setup, screen, root_target, output_path) {
            Ok(()) => Ok("X11 root window"),
            Err(root_error) => {
                let mut last_error = None;
                for target in viewable_x11_windows_by_area(&connection, screen)? {
                    match capture_x11_target(&connection, setup, screen, target, output_path) {
                        Ok(()) => return Ok("X11 viewable window"),
                        Err(error) => last_error = Some(error.to_string()),
                    }
                }
                let window_error =
                    last_error.unwrap_or_else(|| "No viewable X11 windows found".to_string());
                Err(format!(
                    "root capture failed: {root_error}; window capture failed: {window_error}"
                )
                .into())
            }
        }
    }

    fn x11_all_planes() -> u32 {
        u32::MAX
    }

    fn viewable_x11_windows_by_area(
        connection: &RustConnection,
        screen: &Screen,
    ) -> Result<Vec<X11CaptureTarget>, Box<dyn Error>> {
        let mut stack = connection.query_tree(screen.root)?.reply()?.children;
        let mut targets = Vec::new();

        while let Some(window) = stack.pop() {
            if let Ok(cookie) = connection.query_tree(window) {
                if let Ok(tree) = cookie.reply() {
                    stack.extend(tree.children);
                }
            }

            let attributes = match connection.get_window_attributes(window) {
                Ok(cookie) => match cookie.reply() {
                    Ok(attributes) => attributes,
                    Err(_) => continue,
                },
                Err(_) => continue,
            };
            if attributes.map_state != MapState::VIEWABLE {
                continue;
            }
            let geometry = match connection.get_geometry(window) {
                Ok(cookie) => match cookie.reply() {
                    Ok(geometry) => geometry,
                    Err(_) => continue,
                },
                Err(_) => continue,
            };
            if geometry.width == 0 || geometry.height == 0 {
                continue;
            }
            targets.push(X11CaptureTarget {
                window,
                width: geometry.width,
                height: geometry.height,
                depth: geometry.depth,
                visual_id: attributes.visual,
            });
        }

        targets.sort_by_key(|target| {
            std::cmp::Reverse((target.width as u64) * (target.height as u64))
        });
        Ok(targets)
    }

    fn capture_x11_target(
        connection: &RustConnection,
        setup: &x11rb::protocol::xproto::Setup,
        screen: &Screen,
        target: X11CaptureTarget,
        output_path: &Path,
    ) -> Result<(), Box<dyn Error>> {
        let visual = visual_by_id(screen, target.visual_id)
            .ok_or_else(|| format!("Visual {} not found in X11 setup", target.visual_id))?;
        let pixmap_format = setup
            .pixmap_formats
            .iter()
            .find(|format| format.depth == target.depth)
            .ok_or_else(|| format!("No pixmap format for depth {}", target.depth))?;
        let image = connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                target.window,
                0,
                0,
                target.width,
                target.height,
                x11_all_planes(),
            )?
            .reply()?;

        let bytes_per_pixel = cmp::max(1, (pixmap_format.bits_per_pixel as usize + 7) / 8);
        let row_stride = padded_stride(
            target.width as usize,
            pixmap_format.bits_per_pixel as usize,
            pixmap_format.scanline_pad as usize,
        );
        let rgba = x11_image_to_rgba(
            &image.data,
            target.width as usize,
            target.height as usize,
            bytes_per_pixel,
            row_stride,
            setup.image_byte_order,
            visual,
        )?;
        write_png(
            output_path,
            target.width as u32,
            target.height as u32,
            &rgba,
        )
    }

    fn output_path_from_args() -> PathBuf {
        env::args_os()
            .nth(1)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target/rgrab-current-screen.png"))
    }

    fn copy_screenshot(source_path: &Path, output_path: &Path) -> Result<(), Box<dyn Error>> {
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::copy(source_path, output_path)?;
        Ok(())
    }

    fn write_png(
        output_path: &Path,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = File::create(output_path)?;
        let writer = BufWriter::new(file);
        let mut encoder = png::Encoder::new(writer, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(rgba)?;
        Ok(())
    }

    fn visual_by_id(screen: &Screen, visual_id: Visualid) -> Option<&Visualtype> {
        for depth in &screen.allowed_depths {
            for visual in &depth.visuals {
                if visual.visual_id == visual_id {
                    return Some(visual);
                }
            }
        }
        None
    }

    fn padded_stride(width: usize, bits_per_pixel: usize, scanline_pad: usize) -> usize {
        let row_bits = width * bits_per_pixel;
        let padded_bits = ((row_bits + scanline_pad - 1) / scanline_pad) * scanline_pad;
        padded_bits / 8
    }

    fn x11_image_to_rgba(
        data: &[u8],
        width: usize,
        height: usize,
        bytes_per_pixel: usize,
        row_stride: usize,
        byte_order: ImageOrder,
        visual: &Visualtype,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let required = row_stride
            .checked_mul(height)
            .ok_or("X11 image size overflow")?;
        if data.len() < required {
            return Err(format!(
                "X11 image buffer too small: got {}, need {required}",
                data.len()
            )
            .into());
        }

        let mut rgba = vec![0; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let source_offset = y * row_stride + x * bytes_per_pixel;
                let pixel = read_x11_pixel(&data[source_offset..], bytes_per_pixel, byte_order);
                let destination_offset = (y * width + x) * 4;
                rgba[destination_offset] = extract_component(pixel, visual.red_mask as u32);
                rgba[destination_offset + 1] = extract_component(pixel, visual.green_mask as u32);
                rgba[destination_offset + 2] = extract_component(pixel, visual.blue_mask as u32);
                rgba[destination_offset + 3] = 255;
            }
        }
        Ok(rgba)
    }

    fn read_x11_pixel(bytes: &[u8], bytes_per_pixel: usize, byte_order: ImageOrder) -> u32 {
        let mut pixel = 0u32;
        match byte_order {
            ImageOrder::LSB_FIRST => {
                for (index, byte) in bytes.iter().take(bytes_per_pixel.min(4)).enumerate() {
                    pixel |= (*byte as u32) << (index * 8);
                }
            }
            ImageOrder::MSB_FIRST => {
                for byte in bytes.iter().take(bytes_per_pixel.min(4)) {
                    pixel = (pixel << 8) | (*byte as u32);
                }
            }
            _ => {}
        }
        pixel
    }

    fn extract_component(pixel: u32, mask: u32) -> u8 {
        if mask == 0 {
            return 0;
        }
        let shift = mask.trailing_zeros();
        let bits = mask.count_ones();
        let max_value = (1u32 << bits) - 1;
        let value = (pixel & mask) >> shift;
        ((value * 255 + max_value / 2) / max_value) as u8
    }

    fn file_uri_to_path(uri: &str) -> Result<PathBuf, Box<dyn Error>> {
        let rest = uri
            .strip_prefix("file://")
            .ok_or_else(|| format!("Portal returned a non-file URI: {uri}"))?;
        let absolute_path = if let Some(local_path) = rest.strip_prefix("localhost/") {
            format!("/{local_path}")
        } else if rest.starts_with('/') {
            rest.to_string()
        } else {
            return Err(format!("Unsupported file URI authority in: {uri}").into());
        };
        Ok(PathBuf::from(OsString::from(percent_decode(
            &absolute_path,
        )?)))
    }

    fn percent_decode(input: &str) -> Result<String, Box<dyn Error>> {
        let mut output = Vec::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if i + 2 >= bytes.len() {
                    return Err(format!("Invalid percent escape in URI path: {input}").into());
                }
                let high = hex_value(bytes[i + 1])
                    .ok_or_else(|| format!("Invalid percent escape in URI path: {input}"))?;
                let low = hex_value(bytes[i + 2])
                    .ok_or_else(|| format!("Invalid percent escape in URI path: {input}"))?;
                output.push((high << 4) | low);
                i += 3;
            } else {
                output.push(bytes[i]);
                i += 1;
            }
        }
        Ok(String::from_utf8(output)?)
    }

    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::main]
async fn main() {
    if let Err(error) = linux::run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("linux_capture_this_screen only runs on Linux.");
}
