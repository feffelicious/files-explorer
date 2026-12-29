//! Starts the graphics, which takes most of the time until the window shows.
//!
//! Left to itself, egui starts every graphics interface there is and lists the
//! graphics cards twice, and each listing opens every card.

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
use eframe::wgpu::{Adapter, Backends, DeviceType, Surface};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// Milliseconds since the start at which each step was reached.
pub struct Launch {
    started: Instant,
    window: OnceLock<f32>,
    cards: OnceLock<f32>,
    ready: OnceLock<f32>,
    shown: OnceLock<f32>,
}

impl Launch {
    pub fn new(started: Instant) -> Arc<Self> {
        let [window, cards, ready, shown] = Default::default();
        Arc::new(Self { started, window, cards, ready, shown })
    }

    fn mark(&self, step: &OnceLock<f32>) {
        step.get_or_init(|| self.started.elapsed().as_secs_f32() * 1000.0);
    }

    /// The window is about to be made.
    pub fn window(&self) {
        self.mark(&self.window);
    }

    /// Everything is there to draw with.
    pub fn ready(&self) {
        self.mark(&self.ready);
    }

    /// The first picture is on the screen.
    pub fn shown(&self) {
        self.mark(&self.shown);
    }

    pub fn text(&self) -> String {
        let [window, cards, ready, shown] = [&self.window, &self.cards, &self.ready, &self.shown]
            .map(|step| step.get().copied().unwrap_or_default());
        format!(
            "Start-up: {shown:.0} ms. Window after {window:.0}, graphics cards found after {cards:.0}, ready after {ready:.0}."
        )
    }
}

/// The interfaces to try, one set after the other until one works.
///
/// Every Windows 11 has DirectX 12, with or without a graphics card.
/// `WGPU_BACKEND` can name another one first, to compare them.
pub fn choices() -> Vec<Backends> {
    let any = Backends::PRIMARY | Backends::GL;
    let first = if cfg!(windows) { Backends::DX12 } else { any };
    let mut all = vec![Backends::from_env().unwrap_or(first), any];
    all.dedup();
    all
}

pub fn setup(backends: Backends, launch: &Arc<Launch>) -> WgpuConfiguration {
    let mut configuration = WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(new) = &mut configuration.wgpu_setup {
        new.instance_descriptor.backends = backends;
        let launch = Arc::clone(launch);
        // Without this, the list of cards is made again to choose from.
        new.native_adapter_selector = Some(Arc::new(move |cards, surface| {
            launch.mark(&launch.cards);
            choose(cards, surface).ok_or_else(|| "There is nothing to draw with".to_owned())
        }));
    }
    configuration
}

fn choose(cards: &[Adapter], surface: Option<&Surface<'_>>) -> Option<Adapter> {
    let usable = |card: &&Adapter| surface.is_none_or(|s| card.is_surface_supported(s));
    cards.iter().filter(usable).min_by_key(|card| rank(card.get_info().device_type)).cloned()
}

/// The strongest first, as wgpu itself does it.
fn rank(card: DeviceType) -> u8 {
    match card {
        DeviceType::DiscreteGpu => 0,
        DeviceType::IntegratedGpu => 1,
        DeviceType::Other => 2,
        DeviceType::VirtualGpu => 3,
        DeviceType::Cpu => 4,
    }
}
