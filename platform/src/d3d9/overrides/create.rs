//! Creation and reset of planned devices. See [`super::present`] for resets caused by a present.
//!
//! Each attempt of the ladder (see [`super::ladder`]) creates the swap chain first, then the owned targets.
//! The device takes ownership of them once the attempt is accepted. A planned rung is refused if its owned targets cannot be created.

use super::formats::{depth_candidates, target_format};
use super::ladder::{Attempt, DesktopMode, Swap, attempts, log_present_params, run_ladder};
use super::params::{
    DISPLAYMODEEX_SIZE, back_buffer_size, depth_request, display_mode, fill_like_runtime, framebuffer_size,
};
use crate::com::Wrapper as _;
use crate::d3d9::GPU_THREAD_PRIORITY;
use crate::d3d9::bindings::bind_targets;
use crate::d3d9::device_window::DeviceWindow;
use crate::d3d9::failure::{D3DERR_DEVICELOST, D3DERR_INVALIDCALL, D3DERR_NOTAVAILABLE, made, note_failure};
use crate::d3d9::presenter::{DummyWindow, PRESENTER_FAILED, Presenter, Prospect};
use crate::d3d9::scale_pass::ScalePass;
use crate::d3d9::state::{Chain, Created, DepthRequest, DeviceState, Output, Owned, Rung, Settled, TargetSpec};
use crate::d3d9::wrapper::{DeviceWrapper, new_device, real_d3d9, real_device};
use crate::screen::{monitor_size, or_primary, real_rate, refresh_rate};
use crate::session::session;
use crate::thread::MainToken;
use crate::{Hex, log_at, log_once};
use neopatch_policy::config::GameFacingMode;
use neopatch_policy::display::{NonEmptySize, Presentation, Size};
use std::cell::LazyCell;
use std::ffi::c_void;
use std::fmt::Arguments;
use std::ptr::null_mut;
use tracing::{info, warn};
use windows::Win32::Foundation::{E_UNEXPECTED, HWND, S_OK};
use windows::Win32::Graphics::Direct3D9::{
    D3DADAPTER_IDENTIFIER9, D3DCREATE_MULTITHREADED, D3DDEVTYPE, D3DDISPLAYMODEEX, D3DFORMAT, D3DMULTISAMPLE_NONE,
    D3DPRESENT_PARAMETERS, D3DRS_ZENABLE, IDirect3D9Ex, IDirect3DDevice9Ex, IDirect3DSurface9,
};
use windows::core::{HRESULT, Result as WinResult};

/// The current display mode of `adapter`. If Direct3D does not report a size or a real refresh rate,
/// then it is read from the adapter's monitor instead, or from the primary monitor if there is none.
fn adapter_mode(d3d: &IDirect3D9Ex, adapter: u32) -> DesktopMode {
    let monitor = LazyCell::new(|| or_primary(unsafe { d3d.GetAdapterMonitor(adapter) }.0));

    let mut mode = D3DDISPLAYMODEEX { Size: DISPLAYMODEEX_SIZE, ..Default::default() };
    let hr = unsafe { d3d.GetAdapterDisplayModeEx(adapter, &raw mut mode, null_mut()) };
    let hz = real_rate(mode.RefreshRate).unwrap_or_else(|| refresh_rate(*monitor));
    let size = match NonEmptySize::new(Size { w: mode.Width, h: mode.Height }) {
        Some(s) if hr.is_ok() => s,
        _ => monitor_size(*monitor),
    };
    DesktopMode { size, hz }
}

/// Calls `CreateDeviceEx` with the display mode for `pp`. The runtime may modify `pp`.
unsafe fn create_device_ex(
    d3d: &IDirect3D9Ex,
    adapter: u32,
    devtype: D3DDEVTYPE,
    focus: HWND,
    flags: u32,
    pp: &mut D3DPRESENT_PARAMETERS,
) -> Result<IDirect3DDevice9Ex, HRESULT> {
    let mut mode = display_mode(pp);
    let mode_ptr = mode.as_mut().map_or(null_mut(), |m| &raw mut *m);
    made(|dev| unsafe { d3d.CreateDeviceEx(adapter, devtype, focus, flags, &raw mut *pp, mode_ptr, dev) })
}

/// Calls `ResetEx` with the display mode for `pp`. The runtime may modify `pp`.
unsafe fn reset_ex(dev: &IDirect3DDevice9Ex, pp: &mut D3DPRESENT_PARAMETERS) -> WinResult<()> {
    #[cfg(test)]
    test_hooks::check_reset(pp)?;

    let mut mode = display_mode(pp);
    let mode_ptr = mode.as_mut().map_or(null_mut(), |m| &raw mut *m);
    unsafe { dev.ResetEx(&raw mut *pp, mode_ptr) }
}

/// A planned creation or reset.
struct Planned {
    /// The parameters that the game passed.
    requested: D3DPRESENT_PARAMETERS,
    /// The size of the framebuffer that the game requested.
    fb: NonEmptySize,
    /// Where the planned swap chain shows its frames. In a window, the swap chain and a new presenter have the size of the client area.
    /// A presenter that is kept through a reset keeps its size until the next present.
    swap: Swap,
    window: DeviceWindow,
}

impl Planned {
    /// Plans a creation or reset of a device `created` by `d3d`. `previous_swap` is the size of the swap chain of a device being reset.
    /// It is used if the window has no client area (e.g. it is minimized). The swap chain follows the window again at a later present.
    fn new(
        d3d: &IDirect3D9Ex,
        created: Created,
        requested: D3DPRESENT_PARAMETERS,
        fb_fallback: NonEmptySize,
        previous_swap: Option<NonEmptySize>,
    ) -> Self {
        let window = DeviceWindow::new(created.focus, requested.hDeviceWindow.0);
        let fb = framebuffer_size(&requested, fb_fallback);
        let swap = match session().config.display.mode.game_facing() {
            GameFacingMode::Windowed => Swap::Window(window.client_size().or(previous_swap).unwrap_or(fb)),
            GameFacingMode::Fullscreen => Swap::Display(adapter_mode(d3d, created.ordinal)),
        };
        Self { requested, fb, swap, window }
    }

    /// The attempt ladder for this plan. `hidden` is the hidden window for Direct3D 9 if a presenter can be tried.
    /// `flipped` indicates whether the device has shown a frame through flip model on its window.
    fn attempts(&self, hidden: Option<&DummyWindow>, flipped: bool) -> Vec<Attempt> {
        let hidden = hidden.map(|dummy| HWND(dummy.hwnd()));
        attempts(&self.requested, self.swap, HWND(self.window.hwnd()), hidden, flipped)
    }

    /// Prepares the targets that the game draws into once `attempt`'s swap chain has been created on `dev`. `have` is the spec
    /// of the device's current owned targets, which are kept if they still fit. Returns an error if the targets cannot be created.
    ///
    /// On the game's own request, the game draws into the swap chain's back buffer as described by the parameters filled in by the runtime.
    fn fit(
        &self,
        dev: &IDirect3DDevice9Ex,
        attempt: &Attempt,
        have: Option<TargetSpec>,
    ) -> Result<(TargetSpec, Fitted), HRESULT> {
        let depth = depth_request(&self.requested);
        if attempt.rung == Rung::D3d9(Chain::Original) {
            let framebuffer = framebuffer_size(&attempt.pp, self.fb);
            let format = attempt.pp.BackBufferFormat;
            return Ok((TargetSpec { framebuffer, format, depth }, Fitted::NotOwned));
        }
        let format = target_format(self.requested.BackBufferFormat);
        let spec = TargetSpec { framebuffer: self.fb, format, depth };
        let fitted = if have == Some(spec) {
            Fitted::Kept
        } else {
            Fitted::Created(create_targets(dev, spec)?)
        };
        Ok((spec, fitted))
    }

    /// Gets the window ready for the device's frames. Shows it if Direct3D would have (see [`DeviceWindow::reveal`]).
    fn ready_window(&self, tok: &mut MainToken, attempt: &Attempt) {
        self.window
            .reveal(tok, !self.requested.Windowed.as_bool(), !attempt.pp.Windowed.as_bool());
        self.window.drop_gdi_surface(tok);
    }
}

/// Settles on the accepted `attempt` with targets described by `spec` and frames shown by `output`.
/// Fills in the game's parameters `pp` like the runtime does.
fn settle(attempt: &Attempt, spec: TargetSpec, pp: &mut D3DPRESENT_PARAMETERS, output: &Output) -> Settled {
    fill_like_runtime(pp, spec.framebuffer, spec.format);
    let swap_chain = match output {
        Output::Dxgi { presenter, .. } => presenter.size(),
        Output::D3d9(_) | Output::Lost { .. } => back_buffer_size(&attempt.pp),
    };
    Settled::new(spec, swap_chain)
}

/// Logs what a planned creation or reset settled on as `kind`. `wrapper` is the new device's wrapper for a creation.
pub(super) fn log_settled(kind: &'static str, wrapper: Option<Arguments<'_>>, rung: Rung, settled: &Settled) {
    let p = settled.presentation;
    info!(
        kind = kind,
        wrapper = wrapper,
        swap_chain = %p.swap_chain,
        framebuffer = %settled.targets.framebuffer,
        blit = %p.blit,
        filter = ?p.filter,
        via = rung.label(),
    );
}

/// Attempts a creation on the DXGI rung. The device is created by `create` with a dummy swap chain on the hidden window `dummy`.
/// If no presenter can be created for `prospect`, then the device is released and the attempt fails.
fn create_presented(
    planned: &Planned,
    (prospect, dummy): (Prospect, DummyWindow),
    attempt: &mut Attempt,
    create: impl FnOnce(&mut D3DPRESENT_PARAMETERS) -> Result<IDirect3DDevice9Ex, HRESULT>,
) -> Result<(IDirect3DDevice9Ex, Output), HRESULT> {
    let dev = create(&mut attempt.pp)?;
    match Presenter::build(
        &prospect,
        &dev,
        planned.swap.size(),
        planned.fb.get(),
        attempt.pp.BackBufferFormat,
    ) {
        Ok(presenter) => Ok((dev, Output::Dxgi { presenter: Box::new(presenter), dummy })),
        Err(failure) => {
            failure.log(PRESENTER_FAILED);
            abandon(dev, Output::Lost { dummy: Some(dummy) });
            Err(D3DERR_NOTAVAILABLE)
        }
    }
}

/// Releases the device of a failed attempt and everything created on it, followed by its hidden window.
/// Any leftover reference (e.g. from a presenter) would keep the device alive during the next attempt.
fn abandon(dev: IDirect3DDevice9Ex, mut output: Output) {
    output.lose();
    #[cfg(test)]
    test_hooks::note_abandoned(&dev);
    drop(dev);
    drop(output);
}

/// Requests a frame latency of 1 and the highest GPU thread priority. Returns whether each was accepted.
pub(super) fn set_tunables(dev: &IDirect3DDevice9Ex) -> (bool, bool) {
    let latency = unsafe { dev.SetMaximumFrameLatency(1) };
    let priority = unsafe { dev.SetGPUThreadPriority(GPU_THREAD_PRIORITY) };
    (latency.is_ok(), priority.is_ok())
}

/// The owned targets for an attempt.
enum Fitted {
    /// The device keeps its current targets.
    Kept,
    /// New targets replace any current ones.
    Created(Owned),
    /// There are none. The game draws into the buffers that Direct3D created.
    NotOwned,
}

/// Creates the owned targets for `spec`. Returns an error if the render target or a requested depth buffer cannot be created.
fn create_targets(dev: &IDirect3DDevice9Ex, spec: TargetSpec) -> Result<Owned, HRESULT> {
    let TargetSpec { framebuffer: fb, format, depth } = spec;

    let refused = |target, hr: HRESULT| {
        // The rung is refused because its swap chain only shows what the game draws into the owned targets.
        warn!(
            kind = "owned_target_refused",
            target,
            size = %fb,
            format = format.0,
            hr = %Hex(hr.0),
        );
        hr
    };

    #[cfg(test)]
    test_hooks::TARGETS.check().map_err(|hr| refused("render_target", hr))?;

    let (w, h) = (fb.w.get(), fb.h.get());
    let rt = made(|rt| unsafe { dev.CreateRenderTarget(w, h, format, D3DMULTISAMPLE_NONE, 0, true, rt, null_mut()) })
        .map_err(|hr| refused("render_target", hr))?;

    let ds = depth
        .map(|d| depth_buffer(dev, fb, d))
        .transpose()
        .map_err(|hr| refused("depth_buffer", hr))?;

    let pass = ScalePass::new(dev, &rt)
        .inspect_err(|failure| failure.log("scale_pass_refused"))
        .ok();

    info!(
        kind = "owned_targets",
        size = %fb,
        format = format.0,
        ds_requested = depth.map(|d| d.format.0),
        ds_format = ds.as_ref().map(|(_, f)| f.0),
        ds_discard = depth.is_some_and(|d| d.discard),
        scale_pass_ok = pass.is_some(),
    );
    Ok(Owned { rt, ds: ds.map(|(ds, _)| ds), pass })
}

/// Creates a depth buffer of size `fb` with the first format in [`depth_candidates`] that works.
/// Returns the depth buffer and its format, or the last error if no format works.
fn depth_buffer(
    dev: &IDirect3DDevice9Ex,
    fb: NonEmptySize,
    request: DepthRequest,
) -> Result<(IDirect3DSurface9, D3DFORMAT), HRESULT> {
    #[cfg(test)]
    test_hooks::DEPTH.check()?;

    let (w, h) = (fb.w.get(), fb.h.get());
    let mut last = E_UNEXPECTED;
    for format in depth_candidates(request) {
        match made(|ds| unsafe {
            dev.CreateDepthStencilSurface(w, h, format, D3DMULTISAMPLE_NONE, 0, request.discard, ds, null_mut())
        }) {
            Ok(ds) => return Ok((ds, format)),
            Err(hr) => last = hr,
        }
    }
    Err(last)
}

/// The text in a null-terminated array.
fn text_of(chars: &[i8]) -> String {
    let bytes: Vec<_> = chars
        .iter()
        .map(|c| c.cast_unsigned())
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Formats a driver version, which Direct3D packs into one number as 4 16-bit parts.
fn driver_version(packed: i64) -> String {
    let part = |shift: u32| (packed >> shift) & 0xffff;
    format!("{}.{}.{}.{}", part(48), part(32), part(16), part(0))
}

/// Logs the graphics card and driver of `adapter`.
fn log_adapter(d3d: &IDirect3D9Ex, adapter: u32) {
    let mut id = D3DADAPTER_IDENTIFIER9::default();
    // We don't use `D3DENUM_WHQL_LEVEL` because checking the driver's signature takes seconds.
    let hr = unsafe { d3d.GetAdapterIdentifier(adapter, 0, &raw mut id) };
    log_at!(hr.is_ok() => info / warn,
        kind = "adapter",
        ordinal = adapter,
        hr = %Hex(HRESULT::from(hr).0),
        description = %text_of(&id.Description),
        driver = %text_of(&id.Driver),
        driver_version = %driver_version(id.DriverVersion),
        vendor = format_args!("{:#06x}", id.VendorId),
        device = format_args!("{:#06x}", id.DeviceId),
    );
}

pub(in crate::d3d9) unsafe extern "system" fn d3d9_create_device(
    this: *mut c_void,
    adapter: u32,
    devtype: D3DDEVTYPE,
    focus: HWND,
    flags: u32,
    pp: *mut D3DPRESENT_PARAMETERS,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return D3DERR_INVALIDCALL;
    }
    // COM requires the output pointer to be null on failure.
    unsafe { *out = null_mut() };
    let Some(pp_ref) = (unsafe { pp.as_mut() }) else {
        return D3DERR_INVALIDCALL;
    };
    let d3d = unsafe { real_d3d9(this) };
    let flags = flags | D3DCREATE_MULTITHREADED.cast_unsigned();
    let Some(mut tok) = MainToken::current() else {
        // Devices created outside of the render thread are unplanned.
        let result = unsafe { create_device_ex(d3d, adapter, devtype, focus, flags, pp_ref) };
        let code = result.as_ref().err().copied().unwrap_or(S_OK);
        log_present_params("device_created_unplanned", "passthrough", pp_ref, code);
        let Ok(dev) = result else {
            return code;
        };
        unsafe { *out = new_device(dev, this, None).as_ptr() };
        return S_OK;
    };
    let created = Created { ordinal: adapter, focus: focus.0 };
    let planned = Planned::new(d3d, created, *pp_ref, session().resolution.size(), None);
    planned.window.note();
    log_adapter(d3d, adapter);
    let prospect = match planned.swap {
        Swap::Window(_) => Prospect::find(d3d, adapter, planned.window),
        // Exclusive fullscreen has no window to present into.
        Swap::Display(_) => None,
    };
    // A presenter takes the game's window, so Direct3D 9 needs a hidden one.
    let mut dxgi = prospect.and_then(|prospect| {
        let dummy = DummyWindow::create()
            .inspect_err(|failure| failure.log(PRESENTER_FAILED))
            .ok()?;
        Some((prospect, dummy))
    });
    let ladder = planned.attempts(dxgi.as_ref().map(|(_, dummy)| dummy), false);
    let result = run_ladder("device_create_attempt", ladder, |attempt| {
        let create = |pp: &mut _| unsafe { create_device_ex(d3d, adapter, devtype, focus, flags, pp) };
        let (dev, output) = match attempt.rung {
            Rung::Dxgi => {
                let dxgi = dxgi
                    .take()
                    .expect("the ladder tries the DXGI rung once with the hidden window");
                create_presented(&planned, dxgi, attempt, create)?
            }
            Rung::D3d9(chain) => (create(&mut attempt.pp)?, Output::D3d9(chain)),
        };
        match planned.fit(&dev, attempt, None) {
            Ok((spec, fitted)) => Ok((dev, output, spec, fitted)),
            Err(hr) => {
                abandon(dev, output);
                Err(hr)
            }
        }
    });
    let ((dev, output, spec, fitted), attempt) = match result {
        Ok(accepted) => accepted,
        Err(hr) => return hr,
    };
    let settled = settle(&attempt, spec, pp_ref, &output);
    let mut state = DeviceState::new(settled, planned.requested, planned.window, created, output);
    state.adopt(&dev, settled, fitted);
    let wrapper = unsafe { new_device(dev, this, Some(state)) };
    log_settled(
        "device_created",
        Some(format_args!("{wrapper:p}")),
        attempt.rung,
        &settled,
    );
    planned.ready_window(&mut tok, &attempt);
    unsafe { *out = wrapper.as_ptr() };
    S_OK
}

pub(in crate::d3d9) unsafe extern "system" fn device_reset(
    this: *mut c_void,
    pp: *mut D3DPRESENT_PARAMETERS,
) -> HRESULT {
    let Some(pp_ref) = (unsafe { pp.as_mut() }) else {
        return D3DERR_INVALIDCALL;
    };
    let dev = unsafe { real_device(this) };
    let wrapper = unsafe { DeviceWrapper::from_ptr(this) };
    let (Some(mut tok), Some(state)) = (MainToken::current(), wrapper.state()) else {
        if wrapper.state().is_some() {
            // Render-thread presents keep their plans.
            log_once! {
                warn!(kind = "device_reset_off_thread");
            }
        }
        let code = unsafe { reset_ex(dev, pp_ref) }.into();
        log_present_params("device_reset_unplanned", "passthrough", pp_ref, code);
        return code;
    };
    let (created, previous_fb, previous_swap, have, flipped) = {
        let st = state.borrow(&tok);
        (
            st.created,
            st.settled.targets.framebuffer,
            st.settled.presentation.swap_chain,
            st.fitted_for(),
            st.presents.flip_shown,
        )
    };
    // SAFETY: A device wrapper holds a reference to the factory wrapper that created it.
    let d3d = unsafe { real_d3d9(wrapper.d3d9.as_ptr()) };
    let planned = Planned::new(d3d, created, *pp_ref, previous_fb, Some(previous_swap));
    let result = Output::change(&mut tok, state, |output| {
        // The frame in flight is dropped. The presenter itself can be kept if the reset succeeds.
        if let Output::Dxgi { presenter, .. } = output {
            presenter.give_up();
        }
        // The DXGI rung is only tried if there is already a presenter for the same window.
        let hidden = match &*output {
            Output::Dxgi { presenter, dummy } if presenter.stays_on(planned.window) => Some(dummy),
            _ => None,
        };
        let ladder = planned.attempts(hidden, flipped);
        let ((spec, fitted), attempt) = run_ladder("device_reset_attempt", ladder, |attempt| {
            match attempt.rung {
                Rung::Dxgi => {
                    let Output::Dxgi { presenter, .. } = &mut *output else {
                        unreachable!("the ladder only has the DXGI rung for a kept presenter");
                    };
                    unsafe { reset_ex(dev, &mut attempt.pp) }?;
                    // The shared textures must have the size of the new framebuffer.
                    presenter
                        .relink(dev, planned.fb.get(), attempt.pp.BackBufferFormat)
                        .map_err(|failure| {
                            failure.log(PRESENTER_FAILED);
                            D3DERR_NOTAVAILABLE
                        })?;
                }
                Rung::D3d9(chain) => unsafe { output.reset_d3d9(dev, chain, &mut attempt.pp) }?,
            }
            planned.fit(dev, attempt, have)
        })
        // Direct3D 9 may still have a working swap chain (e.g. if only the owned targets were refused).
        // However, the game is told that its reset failed, which means that the device is lost.
        .inspect_err(|_| output.lose())?;
        Ok((settle(&attempt, spec, pp_ref, output), fitted, attempt))
    });
    let (settled, fitted, attempt) = match result {
        Some(Ok(accepted)) => accepted,
        Some(Err(hr)) => return hr,
        None => {
            // One of neopatch's own calls on the device ran the window's procedure, which is resetting the device.
            log_once! {
                warn!(kind = "device_reset_reentered");
            }
            return D3DERR_DEVICELOST;
        }
    };
    {
        let mut st = state.borrow_mut(&tok);
        st.adopt(dev, settled, fitted);
        st.requested = planned.requested;
        st.window = planned.window;
        st.follow.seen = None;
        st.presents.new_run();
    }
    log_settled("device_reset", None, attempt.rung, &settled);
    planned.ready_window(&mut tok, &attempt);
    S_OK
}

impl Output {
    /// Resets Direct3D 9 onto its own swap chain `chain` with the parameters `pp`. If this fails, then the device is lost.
    pub(super) unsafe fn reset_d3d9(
        &mut self,
        dev: &IDirect3DDevice9Ex,
        chain: Chain,
        pp: &mut D3DPRESENT_PARAMETERS,
    ) -> WinResult<()> {
        // This comes first since a presenter must free the window before Direct3D 9 can use it.
        self.lose();
        unsafe { reset_ex(dev, pp) }?;
        // Direct3D 9 has left the hidden window, which this destroys.
        *self = Self::D3d9(chain);
        Ok(())
    }
}

impl Settled {
    /// Places frames drawn into `targets` in a swap chain of size `swap_chain`, scaled as configured.
    pub(super) fn new(targets: TargetSpec, swap_chain: NonEmptySize) -> Self {
        let scaling = session().config.display.scaling;
        let presentation = Presentation::new(swap_chain, targets.framebuffer, scaling);
        Self { targets, presentation }
    }
}

/// Sets `D3DRS_ZENABLE` to whether the game requested a depth buffer. Plain Direct3D 9 does this at creation and after every reset,
/// but the planned swap chain has no automatic depth buffer and `ResetEx` keeps render states.
fn set_depth_test(dev: &IDirect3DDevice9Ex, depth: Option<DepthRequest>) {
    note_failure("SetRenderState(D3DRS_ZENABLE)", unsafe {
        dev.SetRenderState(D3DRS_ZENABLE, depth.is_some().into())
    });
}

impl DeviceState {
    /// The spec of the device's owned targets. Returns `None` if there are none.
    fn fitted_for(&self) -> Option<TargetSpec> {
        self.owned.is_some().then_some(self.settled.targets)
    }

    /// Applies an accepted creation or reset to the device. `fitted` contains the targets described by `settled`.
    fn adopt(&mut self, dev: &IDirect3DDevice9Ex, settled: Settled, fitted: Fitted) {
        let (max_frame_latency_ok, gpu_priority_ok) = set_tunables(dev);
        info!(kind = "device_tunables", max_frame_latency_ok, gpu_priority_ok);

        self.settled = settled;
        match fitted {
            Fitted::Kept => {}
            Fitted::Created(owned) => self.owned = Some(owned),
            Fitted::NotOwned => self.owned = None,
        }
        // If there are no owned targets, then Direct3D has already bound the buffers that it created.
        if let Some(Owned { rt, ds, .. }) = &self.owned {
            bind_targets(dev, Some(rt), ds.as_ref());
        }
        set_depth_test(dev, settled.targets.depth);
    }
}

/// Simulated failures of device creation and resets.
#[cfg(test)]
pub(in crate::d3d9) mod test_hooks {
    use crate::com::other_references;
    use crate::d3d9::failure::{D3DERR_DEVICELOST, D3DERR_INVALIDCALL};
    use crate::d3d9::test_support::Refusal;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Graphics::Direct3D9::{D3DPRESENT_PARAMETERS, D3DSWAPEFFECT_FLIPEX, IDirect3DDevice9Ex};
    use windows::core::HRESULT;

    pub(in crate::d3d9) const D3DERR_OUTOFVIDEOMEMORY: HRESULT = HRESULT(0x8876_017c_u32.cast_signed());

    /// Number of other references to the last abandoned device. `u32::MAX` if there have been none.
    static OTHERS_AT_ABANDON: AtomicU32 = AtomicU32::new(u32::MAX);
    /// Refuses owned render targets.
    pub(in crate::d3d9) static TARGETS: Refusal = Refusal::new(D3DERR_OUTOFVIDEOMEMORY);
    /// Refuses owned depth buffers.
    pub(in crate::d3d9) static DEPTH: Refusal = Refusal::new(D3DERR_OUTOFVIDEOMEMORY);
    /// Refuses all resets.
    pub(in crate::d3d9) static RESETS: Refusal = Refusal::new(D3DERR_DEVICELOST);
    /// Refuses resets to flip-model swap chains.
    pub(in crate::d3d9) static FLIP_MODEL: Refusal = Refusal::new(D3DERR_INVALIDCALL);
    /// Refuses resets to planned swap chains. The game's own request is still accepted.
    pub(in crate::d3d9) static PLAN: Refusal = Refusal::new(D3DERR_INVALIDCALL);

    /// Refuses a reset with `pp` if a test asked for it.
    pub(super) fn check_reset(pp: &D3DPRESENT_PARAMETERS) -> Result<(), HRESULT> {
        RESETS.check()?;
        // Only the game's own request has an automatic depth buffer.
        if !pp.EnableAutoDepthStencil.as_bool() {
            PLAN.check()?;
        }
        if pp.SwapEffect == D3DSWAPEFFECT_FLIPEX {
            FLIP_MODEL.check()?;
        }
        Ok(())
    }

    /// Records the number of references to `dev` besides the caller's.
    pub(super) fn note_abandoned(dev: &IDirect3DDevice9Ex) {
        OTHERS_AT_ABANDON.store(other_references(dev), Ordering::Relaxed);
    }

    /// The number of other references to the last abandoned device. Returns `None` if there has been none.
    pub(in crate::d3d9) fn others_at_abandon() -> Option<u32> {
        let others = OTHERS_AT_ABANDON.load(Ordering::Relaxed);
        (others != u32::MAX).then_some(others)
    }
}
