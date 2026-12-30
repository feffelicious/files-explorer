//! Starts the graphics, which takes most of the time until the window shows.
//!
//! Left to itself, egui starts every graphics interface there is and lists the
//! graphics cards twice, and each listing opens every card.

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
use eframe::wgpu::{Adapter, Backends, DeviceType, Dx12SwapchainKind, InstanceFlags, Surface};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use win::{close_when_asked, set_icon};

#[cfg(not(windows))]
pub fn set_icon(_: isize) {}

#[cfg(not(windows))]
pub fn close_when_asked(_: isize) {}

/// The steps of the start, and when each was reached.
pub struct Launch {
    started: Instant,
    steps: Mutex<Vec<(Step, f32)>>,
    /// Each graphics card, and when it was open.
    cards: Mutex<Vec<(String, f32)>>,
    /// The graphics cards, open ahead of time. Not needed any more once wgpu has them.
    #[cfg(windows)]
    ahead: Mutex<Option<std::sync::mpsc::Receiver<windows::Win32::Graphics::Direct3D12::ID3D12Device>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// All graphics cards are open.
    Open,
    /// The window is about to be made.
    Window,
    /// wgpu knows all graphics cards.
    Cards,
    /// The one to draw with is set up, with what egui needs.
    SetUp,
    /// Fonts are there as well, so everything is ready to draw.
    Ready,
    /// The first picture is on the screen.
    Shown,
}

impl Launch {
    pub fn new(started: Instant) -> Arc<Self> {
        Arc::new(Self {
            started,
            steps: Mutex::default(),
            cards: Mutex::default(),
            #[cfg(windows)]
            ahead: Mutex::default(),
        })
    }

    /// Notes when a step was reached for the first time.
    pub fn reached(&self, step: Step) {
        let mut steps = self.steps.lock().unwrap_or_else(|e| e.into_inner());
        if steps.iter().all(|(s, _)| *s != step) {
            steps.push((step, self.started.elapsed().as_secs_f32() * 1000.0));
        }
    }

    /// Opens the graphics cards in the background, which takes the longest.
    pub fn open_cards(self: &Arc<Self>) {
        // With the checks of a debug build, no device may be there before them.
        #[cfg(windows)]
        if !cfg!(debug_assertions) {
            let (launch, each) = (Arc::clone(self), Arc::clone(self));
            let ahead = win::open_all(move |card| each.is_open(card), move || launch.reached(Step::Open));
            *self.ahead.lock().unwrap_or_else(|e| e.into_inner()) = Some(ahead);
        }
    }

    #[cfg(windows)]
    fn is_open(&self, card: String) {
        let after = self.started.elapsed().as_secs_f32() * 1000.0;
        self.cards.lock().unwrap_or_else(|e| e.into_inner()).push((card, after));
    }

    /// The first picture is on the screen.
    pub fn shown(&self) {
        self.reached(Step::Shown);
        #[cfg(windows)]
        self.ahead.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    pub fn text(&self) -> String {
        let steps = self.steps.lock().unwrap_or_else(|e| e.into_inner());
        let after = |step: Step| steps.iter().find(|(s, _)| *s == step).map_or(0.0, |s| s.1);
        let [open, window, cards, set_up, ready, shown] =
            [Step::Open, Step::Window, Step::Cards, Step::SetUp, Step::Ready, Step::Shown].map(after);
        let mut text = format!(
            "Start-up: {shown:.0} ms. Window after {window:.0}, graphics cards open after {open:.0} and found \
             after {cards:.0}, set up after {set_up:.0}, ready after {ready:.0}."
        );
        let each = self.cards.lock().unwrap_or_else(|e| e.into_inner());
        for (i, (card, after)) in each.iter().enumerate() {
            text += &format!("{} {card} after {after:.0}", if i == 0 { " Open:" } else { "," });
        }
        if !each.is_empty() {
            text.push('.');
        }
        text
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

/// Whether Windows is to take the window for one that others can be seen through.
///
/// Nothing can, as everything is painted. But otherwise a graphics driver may
/// hand the pictures to the screen directly, as for a game, and with a variable
/// refresh rate the screen then follows the window. As that only draws when
/// something changes, the rate goes up and down all the time, and an OLED
/// screen flickers. This way Windows always puts the picture of the whole
/// screen together itself, at a steady rate.
pub const SEE_THROUGH: bool = cfg!(windows);

pub fn setup(backends: Backends, launch: &Arc<Launch>) -> WgpuConfiguration {
    let mut configuration = WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(new) = &mut configuration.wgpu_setup {
        let instance = &mut new.instance_descriptor;
        instance.backends = backends;
        // This compiles shaders at every start, to check a way of drawing that nothing here uses.
        instance.flags.remove(InstanceFlags::VALIDATION_INDIRECT_CALL);
        // Shaders are compiled at every start as well. Windows would spend most of
        // that time on optimising them, and the graphics driver does so again.
        // `WGPU_DEBUG=0` brings that back, to compare.
        if backends == Backends::DX12 && std::env::var_os("WGPU_DEBUG").is_none() {
            instance.flags.insert(InstanceFlags::DEBUG);
        }
        let kind = &mut instance.backend_options.dx12.presentation_system;
        *kind = Dx12SwapchainKind::from_env().unwrap_or(Dx12SwapchainKind::DxgiFromVisual);
        let launch = Arc::clone(launch);
        // Without this, the list of cards is made again to choose from.
        new.native_adapter_selector = Some(Arc::new(move |cards, surface| {
            launch.reached(Step::Cards);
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
