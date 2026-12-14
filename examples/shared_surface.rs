//! Texture rendered on a separate D3D11 device and shown through a GPUI surface with UI on top.

// D3D11 only.
#[cfg(windows)]
mod windows_only {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::{
        div, prelude::*, px, rgb, rgba, size, surface, App, Application, Bounds, Context, ObjectFit, SharedTexture,
        Window, WindowBounds, WindowOptions,
    };
    use windows::core::Interface;
    use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{IDXGIKeyedMutex, IDXGIResource1};

    const W: u32 = 1920;
    const H: u32 = 1080;

    struct Producer {
        handle: isize,
        frames: Arc<AtomicU64>,
    }

    fn start_producer() -> anyhow::Result<Producer> {
        let (tx, rx) = std::sync::mpsc::channel::<anyhow::Result<isize>>();
        let frames = Arc::new(AtomicU64::new(0));
        let counter = frames.clone();
        std::thread::spawn(move || {
            let setup = || -> anyhow::Result<(ID3D11DeviceContext, ID3D11RenderTargetView, IDXGIKeyedMutex, isize)> {
                let mut device = None;
                let mut context = None;
                unsafe {
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
                        Default::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                }
                let device = device.unwrap();
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: W,
                    Height: H,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0) as u32,
                };
                let mut texture = None;
                unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
                let texture = texture.unwrap();
                let mut view = None;
                unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut view))? };
                let resource: IDXGIResource1 = texture.cast()?;
                let handle: HANDLE = unsafe { resource.CreateSharedHandle(None, GENERIC_ALL.0, None)? };
                Ok((context.unwrap(), view.unwrap(), texture.cast()?, handle.0 as isize))
            };
            let (context, view, mutex, handle) = match setup() {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = tx.send(Ok(handle));
            let start = Instant::now();
            loop {
                let t = start.elapsed().as_secs_f32();
                let color = [0.5 + 0.5 * (t * 1.3).sin(), 0.5 + 0.5 * (t * 0.7).cos(), 0.6, 1.0];
                unsafe {
                    if mutex.AcquireSync(0, 100).is_ok() {
                        context.ClearRenderTargetView(&view, &color);
                        context.Flush();
                        let _ = mutex.ReleaseSync(0);
                    }
                }
                counter.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(16));
            }
        });
        let handle = rx.recv()??;
        Ok(Producer { handle, frames })
    }

    struct View {
        producer: Producer,
    }

    impl Render for View {
        fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            window.request_animation_frame();
            let texture = SharedTexture { handle: self.producer.handle, id: 1, width: W, height: H };
            div()
                .size_full()
                .bg(rgb(0x101014))
                .child(surface(texture).size_full().object_fit(ObjectFit::Contain).rounded(px(16.)))
                .child(
                    div()
                        .absolute()
                        .bottom(px(24.))
                        .left(px(24.))
                        .px(px(16.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(rgba(0x000000aa))
                        .text_color(rgb(0xffffff))
                        .child(format!("frames {}", self.producer.frames.load(Ordering::Relaxed))),
                )
        }
    }

    pub fn main() {
        let producer = start_producer().expect("producer");
        Application::new().run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(960.), px(600.)), cx);
            cx.open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() }, |_, cx| {
                cx.new(|_| View { producer })
            })
            .unwrap();
        });
    }
}

#[cfg(windows)]
fn main() {
    windows_only::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This example needs Windows.");
}
