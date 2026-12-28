"""
Generates the vtables of neopatch's Direct3D 8 objects, which translate to Direct3D 9.
This is used by `gen_com_forwarders.py`.

The `windows` crate has no Direct3D 8 bindings, so the interfaces are read from MinGW-w64's `d3d8.h`. Each slot is one of:

- An override, listed in `INTERFACES` (implemented in platform/src/d3d8/overrides.rs)
- A forward to the Direct3D 9 method with the same name (`crate::com::forward!`). Both methods must take the same parameters,
  and none of the parameters can be interface pointers, interface IDs, or structures with different layouts across versions.
- A refusal, which logs an error once and fails (`refuse8!`). This is used for all other methods.
"""

import os
import re
import subprocess
import sys
import textwrap

EXPECT_WILDCARD_IMPORTS = "#![cfg_attr(not(test), expect(clippy::wildcard_imports))]"

# Direct3D 8 interface -> the Direct3D 9 interface of its wrapped object, forwarder prefix, static vtable name, wrapper type,
# and overrides {method: Rust path}. Methods in `refused` must not be forwarded even though Direct3D 9 has a matching method.
O = "super::overrides::"
INTERFACES = {
    "IDirect3D8": {
        "d3d9": "IDirect3D9",
        "prefix": "d3d8",
        "static": "D3D8_VTBL",
        "wrapper": "super::wrapper::D3d8",
        "overrides": {
            "CheckDeviceMultiSampleType": O + "d3d8_check_device_multi_sample_type",
            "GetDeviceCaps": O + "d3d8_get_device_caps",
            "CreateDevice": O + "d3d8_create_device",
        },
    },
    "IDirect3DDevice8": {
        "d3d9": "IDirect3DDevice9",
        "prefix": "dev8",
        "static": "DEVICE8_VTBL",
        "wrapper": "super::wrapper::Device8",
        "overrides": {
            "ResourceManagerDiscardBytes": O + "device8_resource_manager_discard_bytes",
            "GetDirect3D": O + "device8_get_direct3d",
            "GetDeviceCaps": O + "device8_get_device_caps",
            "GetDisplayMode": O + "device8_get_display_mode",
            "Reset": O + "device8_reset",
            "GetBackBuffer": O + "device8_get_back_buffer",
            "GetRasterStatus": O + "device8_get_raster_status",
            "SetGammaRamp": O + "device8_set_gamma_ramp",
            "GetGammaRamp": O + "device8_get_gamma_ramp",
            "CreateTexture": O + "device8_create_texture",
            "CreateVertexBuffer": O + "device8_create_vertex_buffer",
            "CreateIndexBuffer": O + "device8_create_index_buffer",
            "CreateRenderTarget": O + "device8_create_render_target",
            "CreateImageSurface": O + "device8_create_image_surface",
            "CopyRects": O + "device8_copy_rects",
            "UpdateTexture": O + "device8_update_texture",
            "SetRenderState": O + "device8_set_render_state",
            "GetRenderState": O + "device8_get_render_state",
            "ApplyStateBlock": O + "device8_apply_state_block",
            "CaptureStateBlock": O + "device8_capture_state_block",
            "DeleteStateBlock": O + "device8_delete_state_block",
            "CreateStateBlock": O + "device8_create_state_block",
            "GetTexture": O + "device8_get_texture",
            "SetTexture": O + "device8_set_texture",
            "GetTextureStageState": O + "device8_get_texture_stage_state",
            "SetTextureStageState": O + "device8_set_texture_stage_state",
            "DrawIndexedPrimitive": O + "device8_draw_indexed_primitive",
            "DrawIndexedPrimitiveUP": O + "device8_draw_indexed_primitive_up",
            "SetVertexShader": O + "device8_set_vertex_shader",
            "GetVertexShader": O + "device8_get_vertex_shader",
            "SetStreamSource": O + "device8_set_stream_source",
            "SetIndices": O + "device8_set_indices",
            "GetIndices": O + "device8_get_indices",
            "SetPixelShader": O + "device8_set_pixel_shader",
            "GetPixelShader": O + "device8_get_pixel_shader",
        },
        # Recorded state blocks are not translated. `EndStateBlock` returns a token in Direct3D 8 and an object in Direct3D 9.
        "refused": {"BeginStateBlock"},
    },
    "IDirect3DSurface8": {
        "d3d9": "IDirect3DSurface9",
        "prefix": "surf8",
        "static": "SURFACE8_VTBL",
        "wrapper": "super::wrapper::Surface8",
        "overrides": {
            "GetDevice": O + "resource8_get_device",
            "GetContainer": O + "surface8_get_container",
            "GetDesc": O + "surface8_get_desc",
        },
    },
    "IDirect3DTexture8": {
        "d3d9": "IDirect3DTexture9",
        "prefix": "tex8",
        "static": "TEXTURE8_VTBL",
        "wrapper": "super::wrapper::Texture8",
        "overrides": {
            "GetDevice": O + "resource8_get_device",
            "GetLevelDesc": O + "texture8_get_level_desc",
            "GetSurfaceLevel": O + "texture8_get_surface_level",
        },
    },
    "IDirect3DVertexBuffer8": {
        "d3d9": "IDirect3DVertexBuffer9",
        "prefix": "vb8",
        "static": "VERTEX_BUFFER8_VTBL",
        "wrapper": "super::wrapper::VertexBuffer8",
        "overrides": {"GetDevice": O + "resource8_get_device"},
    },
    "IDirect3DIndexBuffer8": {
        "d3d9": "IDirect3DIndexBuffer9",
        "prefix": "ib8",
        "static": "INDEX_BUFFER8_VTBL",
        "wrapper": "super::wrapper::IndexBuffer8",
        "overrides": {"GetDevice": O + "resource8_get_device"},
    },
}

# C types that are 32-bit integers. This includes two enumerations where some values differ between Direct3D 8 and Direct3D 9.
INTEGERS = {"UINT", "DWORD", "D3DCOLOR", "ULONG", "int", "INT", "D3DRENDERSTATETYPE", "D3DTEXTURESTAGESTATETYPE"}
# Enumerations with the same values in both versions.
ENUMS = {"D3DFORMAT", "D3DPOOL", "D3DDEVTYPE", "D3DMULTISAMPLE_TYPE", "D3DBACKBUFFER_TYPE", "D3DPRIMITIVETYPE",
         "D3DTRANSFORMSTATETYPE", "D3DSTATEBLOCKTYPE", "D3DRESOURCETYPE"}
# By-value types that are not integers.
VALUES = {"float": "f32", "WINBOOL": "BOOL", "BOOL": "BOOL", "HWND": "HWND", "HMONITOR": "HMONITOR",
          "REFIID": "*const GUID", "REFGUID": "*const GUID", "HRESULT": "HRESULT"}
# Structures with the same layout in both versions (named without the version digit) and their Rust types.
# Methods with pointers to other structures are never forwarded.
SAME_LAYOUT = {
    "RECT": "RECT", "POINT": "POINT", "RGNDATA": "RGNDATA", "PALETTEENTRY": "PALETTEENTRY",
    "D3DMATRIX": "Matrix4x4", "D3DRECT": "D3DRECT", "D3DDISPLAYMODE": "D3DDISPLAYMODE",
    "D3DDEVICE_CREATION_PARAMETERS": "D3DDEVICE_CREATION_PARAMETERS", "D3DRASTER_STATUS": "D3DRASTER_STATUS",
    "D3DGAMMARAMP": "D3DGAMMARAMP", "D3DLOCKED_RECT": "D3DLOCKED_RECT", "D3DVIEWPORT": "D3DVIEWPORT9",
    "D3DMATERIAL": "D3DMATERIAL9", "D3DLIGHT": "D3DLIGHT9", "D3DCLIPSTATUS": "D3DCLIPSTATUS9",
    "D3DRECTPATCH_INFO": "D3DRECTPATCH_INFO", "D3DTRIPATCH_INFO": "D3DTRIPATCH_INFO",
    "D3DVERTEXBUFFER_DESC": "D3DVERTEXBUFFER_DESC", "D3DINDEXBUFFER_DESC": "D3DINDEXBUFFER_DESC",
}
# Structures with a different layout in Direct3D 8. These are opaque if no override uses them.
OWN_LAYOUT = {"D3DPRESENT_PARAMETERS": "PresentParameters8", "D3DCAPS8": "Caps8", "D3DSURFACE_DESC": "SurfaceDesc8",
              "D3DADAPTER_IDENTIFIER8": "c_void"}
# Other pointees.
SCALAR_POINTEES = {"void": "c_void", "BYTE": "u8", "float": "f32", "WINBOOL": "BOOL"}

# `DECLARE_INTERFACE_(name, base)`, or MinGW-w64 14's `DECLARE_INTERFACE_IID_(name, base, "iid")`.
INTERFACE = re.compile(r"DECLARE_INTERFACE(?:_IID)?_\((\w+),\s*(\w+)(?:,\s*\"[^\"]*\")?\)\s*\{(.*?)\n\};", re.S)
METHOD = re.compile(
    r"STDMETHOD(?:_\(\s*([^,()]+?)\s*,\s*(\w+)\s*\)|\(\s*(\w+)\s*\))\s*\(\s*THIS_?\s*([^;]*?)\)\s*PURE\s*;")
GUID_LINE = re.compile(r"DEFINE_GUID\((IID_\w+),\s*([^)]*)\)")


def include_dir():
    """The directory where the MinGW-w64 compiler finds `d3d8.h`."""
    cmd = ["i686-w64-mingw32-gcc", "-E", "-x", "c", "-"]
    try:
        r = subprocess.run(cmd, input="#include <d3d8.h>\n", capture_output=True, text=True)
    except OSError as e:
        sys.exit(f"`{' '.join(cmd)}` could not run (the Direct3D 8 vtables are read from MinGW-w64's headers): {e}")
    m = re.search(r'"([^"]*)[/\\]d3d8\.h"', r.stdout)
    if r.returncode != 0 or not m:
        sys.exit(f"MinGW-w64's d3d8.h was not found:\n{r.stderr}")
    return m.group(1)


def parse(path):
    """A header's interfaces {name: [(method, return type, [(base type, stars, const)])]}, their bases {name: base}, and interface IDs.
    Methods are in slot order and include inherited ones."""
    with open(path, encoding="latin-1") as f:
        src = f.read()
    interfaces, bases = {}, {}
    for name, base, body in INTERFACE.findall(src):
        body = " ".join(re.sub(r"/\*.*?\*/", "", body, flags=re.S).split())
        methods = []
        for ret, name_a, name_b, args in METHOD.findall(body):
            params = []
            for arg in (a.strip() for a in args.split(",")):
                if not arg:
                    continue
                tokens = arg.replace("*", " * ").split()
                const = "const" in tokens
                tokens = [t for t in tokens if t not in ("const", "struct")]
                stars = tokens.count("*")
                params.append((tokens[0], stars, const))
            methods.append((name_a or name_b, ret or "HRESULT", params))
        if len(body.split("PURE")) - 1 != len(methods):
            sys.exit(f"{path}: {name} has methods the parser did not read")
        interfaces[name] = methods
        bases[name] = base
    guids = {name: [v.strip() for v in values.split(",")] for name, values in GUID_LINE.findall(src)}
    return interfaces, bases, guids


def value_class(base, stars):
    """A parameter's class. Parameters with the same class are passed in the same way and point to the same type."""
    if stars == 0:
        if base in INTEGERS:
            return ("int", 0)
        return (base, 0)
    if base in ("void", "BYTE"):
        base = "raw"
    elif base in INTEGERS:
        base = "int"
    return (re.sub(r"[89]$", "", base), stars)


def same_call(method, d3d9_methods):
    """Whether `method` can be forwarded to Direct3D 9's method with the same name."""
    name, ret, params = method
    found = [m for m in d3d9_methods if m[0] == name]
    if not found:
        return False
    _, ret9, params9 = found[0]
    if value_class(ret, 0) != value_class(ret9, 0) or len(params) != len(params9):
        return False
    for (base, stars, _), (base9, stars9, _) in zip(params, params9):
        if value_class(base, stars) != value_class(base9, stars9):
            return False
        if base.startswith("IDirect3D") or base == "REFIID":
            return False
        pointee = value_class(base, stars)[0]
        if stars and pointee not in SAME_LAYOUT and pointee not in ("int", "raw", "float", "WINBOOL"):
            return False
    return True


def rust_type(iface, method, base, stars, const):
    where = f"{iface}::{method}"
    if stars == 0:
        if base in INTEGERS:
            return "u32"
        if base in ENUMS:
            return base
        if base in VALUES:
            return VALUES[base]
        sys.exit(f"{where}: no Rust type for the by-value C type {base}")
    if base.startswith("IDirect3D"):
        pointee = "c_void"
    elif base in INTEGERS:
        pointee = "u32"
    elif base in SCALAR_POINTEES:
        pointee = SCALAR_POINTEES[base]
    elif base in OWN_LAYOUT:
        pointee = OWN_LAYOUT[base]
    elif re.sub(r"[89]$", "", base) in SAME_LAYOUT:
        pointee = SAME_LAYOUT[re.sub(r"[89]$", "", base)]
    else:
        sys.exit(f"{where}: no Rust type for a pointer to the C type {base}")
    return ("*const " if const else "*mut ") + "*mut " * (stars - 1) + pointee


def lineage(iface, bases):
    """`iface` and the interfaces that it inherits from, base first. Excludes `IUnknown`."""
    return [] if iface == "IUnknown" else lineage(bases[iface], bases) + [iface]


def iid_const(iface):
    """The name of an interface ID's constant (e.g. `IID_IDIRECT3D_BASE_TEXTURE8` for `IDirect3DBaseTexture8`)."""
    rest = re.sub(r"(?<=[a-z])(?=[A-Z])", "_", iface.removeprefix("IDirect3D")).upper()
    return "IID_IDIRECT3D" + (rest if rest == "8" else "_" + rest)


def emit(windows_src, collect):
    """The generated module's source. `windows_src` is the source of the `windows` crate's Direct3D 9 bindings,
    and `collect` is `gen_com_forwarders.collect`."""
    inc = include_dir()
    d3d8, bases, guids = parse(os.path.join(inc, "d3d8.h"))
    d3d9, _, _ = parse(os.path.join(inc, "d3d9.h"))
    head = [
        "//! Generated by `tools/gen_com_forwarders.py` (`gen_d3d8_forwarders.py`) from MinGW-w64's `d3d8.h` and `d3d9.h`. Do not edit.",
        "//!",
        "//! The vtables of the Direct3D 8 objects. Excluding the `IUnknown` methods, each slot is an override (`super::overrides`),",
        "//! a jump to the equivalent Direct3D 9 method (`forward!`), or a refusal (`refuse8!`).",
        "//!",
    ]
    out = [
        "",
        "#![expect(non_snake_case, unused_variables)]",
        EXPECT_WILDCARD_IMPORTS,
        "",
        "use super::types::{Caps8, PresentParameters8, SurfaceDesc8};",
        "use super::refuse8;",
        "use crate::com::forward;",
        "use crate::d3d9::D3DERR_NOTAVAILABLE;",
        "use std::ffi::c_void;",
        "use windows::Win32::Foundation::{HWND, POINT, RECT};",
        "use windows::Win32::Graphics::Direct3D9::*;",
        "use windows::Win32::Graphics::Gdi::{HMONITOR, PALETTEENTRY, RGNDATA};",
        "use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface as _};",
        "use windows_numerics::Matrix4x4;",
        "",
    ]
    lineages = {iface: lineage(iface, bases) for iface in INTERFACES}
    for name in sorted({name for names in lineages.values() for name in names}):
        v = guids[f"IID_{name}"]
        if len(v) != 11:
            sys.exit(f"{name}: expected eleven values, found {v}")
        const = iid_const(name)
        out.append(f"pub(super) const {const}: GUID = GUID::from_values({v[0]}, {v[1]}, {v[2]}, [{', '.join(v[3:])}]);")
    out.append("")
    for iface, spec in INTERFACES.items():
        methods = d3d8[iface]
        if [m[0] for m in methods[:3]] != ["QueryInterface", "AddRef", "Release"]:
            sys.exit(f"{iface} does not begin with IUnknown's three methods")
        vtbl9 = f"{spec['d3d9']}_Vtbl"
        _, in_crate = collect(windows_src, vtbl9)
        depth9 = {m[1]: m[0] for m in in_crate}
        overrides, refused = spec["overrides"], spec.get("refused", set())
        names = {m[0] for m in methods}
        if unknown := (set(overrides) | refused) - names:
            sys.exit(f"{iface} has no method(s) {sorted(unknown)}")
        prefix, w = spec["prefix"], spec["wrapper"]
        fields, inits, bodies, tally = [], [], [], {"overridden": [], "forwarded": [], "refused": []}
        for name, ret, params in methods:
            types = [rust_type(iface, name, *p) for p in params]
            ret_s = "" if ret == "void" else f" -> {rust_type(iface, name, ret, 0, False)}"
            fields.append(
                f"pub(super) {name}: unsafe extern \"system\" fn({', '.join(['*mut c_void'] + types)}){ret_s},")
            args = ", ".join(f"a{i}: {t}" for i, t in enumerate(types, 1))
            if name == "QueryInterface":
                inits.append(f"{name}: crate::com::query_own_interface::<{w}>,")
            elif name == "AddRef":
                inits.append(f"{name}: crate::com::add_ref,")
            elif name == "Release":
                inits.append(f"{name}: crate::com::release::<{w}>,")
            elif name in overrides:
                if name in refused:
                    sys.exit(f"{iface}::{name} is both overridden and refused")
                inits.append(f"{name}: {overrides[name]},")
                tally["overridden"].append(name)
            elif name not in refused and same_call((name, ret, params), d3d9[spec["d3d9"]]):
                if name not in depth9:
                    sys.exit(f"{vtbl9} of the `windows` crate has no {name}")
                slot = "base__." * depth9[name] + name
                bodies.append(f"forward!({prefix}_{name}({args}){ret_s}, {vtbl9}, {slot});")
                inits.append(f"{name}: {prefix}_{name},")
                tally["forwarded"].append(name)
            else:
                # Refused methods set output interfaces to null.
                outs = [f"a{i}" for i, (base, stars, _) in enumerate(params, 1)
                        if base.startswith("IDirect3D") and stars == 2]
                clears = f" clears [{', '.join(outs)}]" if outs else ""
                # The only refused method without a result returns a count.
                failure = "D3DERR_NOTAVAILABLE" if ret == "HRESULT" else "0"
                bodies.append(f"refuse8!({prefix}_{name}({args}){ret_s}, {failure}, \"{iface}::{name}\"{clears});")
                inits.append(f"{name}: {prefix}_{name},")
                tally["refused"].append(name)
        line = (f"- `{iface}`, {len(methods)} slots: {len(tally['overridden'])} overridden, "
                f"{len(tally['forwarded'])} forwarded, {len(tally['refused'])} refused"
                + (f" ({', '.join(tally['refused'])})." if tally["refused"] else "."))
        head.extend(textwrap.wrap(line, 140, initial_indent="//! ", subsequent_indent="//!   "))
        out.append(f"// ===== {iface}: {len(methods)} slots =====")
        out.append("#[repr(C)]")
        out.append(f"pub(super) struct {iface}Vtbl {{")
        out.extend(fields)
        out.append("}")
        out.extend(bodies)
        out.append(f"pub(super) static {spec['static']}: {iface}Vtbl = {iface}Vtbl {{")
        out.extend(inits)
        out.append("};")
        iids = ", ".join(["IUnknown::IID"] + [iid_const(name) for name in lineages[iface]])
        out.append(f"/// The interfaces of an `{iface}`.")
        out.append(f"pub(super) const {spec['static'].replace('_VTBL', '_IIDS')}: &[GUID] = &[{iids}];")
        out.append("")
    return "\n".join(head + out) + "\n"
