/* 
 * Compiles the shaders that scale the game's picture and writes them to platform/src/d3d9/shaders.rs (`just gen-shaders`).
 *
 * The DXGI path uses D3D10 shaders (a vertex shader and a pixel shader for each filter).
 * The D3D9 path uses D3D9 pixel shaders written in assembly that compute the same results;
 * they're written in assembly because Wine's compiler generates swizzles forbidden under `ps_2_0`.
 * Their bytecode is included because a shader compiler may not be available at runtime.
 *
 * This runs under Wine, so D3DCompile and D3DAssemble are those of Wine's d3dcompiler_47.dll. Their output may differ
 * from Microsoft's and between Wine versions. The header of the committed file indicates the Wine version that generated it.
 *
 * Build: i686-w64-mingw32-gcc -O2 -Wall -Wextra -o gen_shaders.exe tools/gen_shaders.c -static-libgcc -ld3dcompiler_47
 * Run:   gen_shaders.exe <path of the file to write>
 */

#include <windows.h>
#include <stdio.h>
#include <d3dcompiler.h>

struct shader {
    // `target` is the profile that HLSL is compiled for, or null for assembly.
    const char *name, *target, *doc;
    // The source, one line per entry. Null-terminated.
    const char *lines[80];
};

// An export of d3dcompiler_47.dll missing from its header.
typedef HRESULT (WINAPI *assemble_fn)(const void *data, SIZE_T size, const char *name, const D3D_SHADER_MACRO *defines,
                                      ID3DInclude *include, UINT flags, ID3DBlob **code, ID3DBlob **errors);

/* The fields of `neopatch_policy::display::Sampling` in order.
 * Used for the constant buffer in the DXGI shaders and c0–c4 in the D3D9 shaders. */
#define SAMPLING \
    "cbuffer sampling : register(b0) {", \
    "    float4 size, offset, slope, texel, shift;", \
    "};"

static const struct shader shaders[] = {
    {
        "SCALE_VS", "vs_4_0",
        "The vertex shader.",
        {
            SAMPLING,
            "struct v2p { float4 pos : SV_Position; float4 u : TEXCOORD0; };",
            "v2p main(uint id : SV_VertexID) {",
            "    v2p o;",
            "    // The position in the viewport, from 0 at its top left corner to 1 at its bottom right corner.",
            "    float2 at = float2(id == 1 ? 2. : 0., id == 2 ? 2. : 0.);",
            "    o.pos = float4(at.x * 2. - 1., 1. - at.y * 2., 0., 1.);",
            "    o.u = at.xyxy * size + offset;",
            "    return o;",
            "}",
            NULL,
        },
    },
    {
        "INTEGER_PS", "ps_4_0",
        "The pixel shader for `neopatch_policy::display::Filter::Integer`. The picture's alpha is ignored.",
        {
            "Texture2D picture : register(t0);",
            "SamplerState how : register(s0);",
            SAMPLING,
            "// u is the pixel's center in texels.",
            "float4 main(float4 pos : SV_Position, float4 u : TEXCOORD0) : SV_Target {",
            "    return float4(picture.Sample(how, u.xy * texel.xy).rgb, 1.);",
            "}",
            NULL,
        },
    },
    {
        "MAGNIFY_PS", "ps_4_0",
        "The pixel shader for `neopatch_policy::display::Filter::Magnify`. The picture's alpha is ignored.",
        {
            "Texture2D picture : register(t0);",
            "SamplerState how : register(s0);",
            SAMPLING,
            "// u is the pixel's center in texels.",
            "float4 main(float4 pos : SV_Position, float4 u : TEXCOORD0) : SV_Target {",
            "    // The texel edge nearest to the center. The footprint lies within the 2 texels on either side of it.",
            "    float2 edge = round(u.xy);",
            "    // The share of the footprint after the edge.",
            "    float2 s = saturate((u.xy - edge) * slope.xy + 0.5);",
            "    return float4(picture.Sample(how, (edge + s) * texel.xy + shift.xy).rgb, 1.);",
            "}",
            NULL,
        },
    },
    {
        "MINIFY_PS", "ps_4_0",
        "The pixel shader for `neopatch_policy::display::Filter::Minify`. The picture's alpha is ignored.",
        {
            "Texture2D picture : register(t0);",
            "SamplerState how : register(s0);",
            SAMPLING,
            "// u is the centers of the quarters in texels, as (left, top, right, bottom).",
            "float4 main(float4 pos : SV_Position, float4 u : TEXCOORD0) : SV_Target {",
            "    float4 edge = round(u);",
            "    float4 s = saturate((u - edge) * slope + 0.5);",
            "    float4 p = (edge + s) * texel + shift;",
            "    float3 sum = picture.Sample(how, p.xy).rgb + picture.Sample(how, p.zy).rgb",
            "               + picture.Sample(how, p.xw).rgb + picture.Sample(how, p.zw).rgb;",
            "    return float4(0.25 * sum, 1.);",
            "}",
            NULL,
        },
    },
    {
        "INTEGER_PS9", NULL,
        "[`INTEGER_PS`] for Direct3D 9.",
        {
            "ps_2_0",
            "// t0: the pixel's center in texels. c3: texel as in INTEGER_PS.",
            "def c5, 1., 0., 0., 0.",
            "dcl t0",
            "dcl_2d s0",
            "mul r0, t0, c3",
            "texld r0, r0, s0",
            "// The picture's alpha is ignored.",
            "mov r0.w, c5.x",
            "mov oC0, r0",
            NULL,
        },
    },
    {
        "MAGNIFY_PS9", NULL,
        "[`MAGNIFY_PS`] for Direct3D 9.",
        {
            "ps_2_0",
            "// t0: the pixel's center in texels. c2–c4: slope, texel and shift as in MAGNIFY_PS.",
            "def c5, 0.5, 1., 0., 0.",
            "dcl t0",
            "dcl_2d s0",
            "add r1, t0, c5.x",
            "frc r0, r1",
            "add r1, r1, -r0                 // edge",
            "add r0, t0, -r1",
            "mul r0, r0, c2",
            "add_sat r0, r0, c5.x            // s",
            "add r0, r0, r1",
            "mul r0, r0, c3",
            "add r0, r0, c4                  // the tap, in texture coordinates",
            "texld r0, r0, s0",
            "// The picture's alpha is ignored.",
            "mov r0.w, c5.y",
            "mov oC0, r0",
            NULL,
        },
    },
    {
        "MINIFY_PS9", NULL,
        "[`MINIFY_PS`] for Direct3D 9.",
        {
            "ps_2_0",
            "// t0: the centers of the quarters in texels, as (left, top, right, bottom).",
            "// c2 to c4: slope, texel and shift as in MINIFY_PS.",
            "def c5, 0.5, 1., 0.25, 0.",
            "dcl t0",
            "dcl_2d s0",
            "add r1, t0, c5.x",
            "frc r0, r1",
            "add r1, r1, -r0                 // edge",
            "add r0, t0, -r1",
            "mul r0, r0, c2",
            "add_sat r0, r0, c5.x            // s",
            "add r0, r0, r1",
            "mul r0, r0, c3",
            "add r0, r0, c4                  // the taps, in texture coordinates",
            "// texld reads whole registers, so each tap's coordinates are moved to .xy.",
            "mov r1, r0.zxyw",
            "mov r1.y, r0.w                  // (right, bottom)",
            "texld r2, r0, s0                // (left, top)",
            "texld r3, r1, s0",
            "mov r1.y, r0.y                  // (right, top)",
            "mov r0.y, r0.w                  // (left, bottom)",
            "texld r4, r0, s0",
            "texld r5, r1, s0",
            "add r2, r2, r3",
            "add r4, r4, r5",
            "add r2, r2, r4",
            "mul r2, r2, c5.z",
            "// The picture's alpha is ignored.",
            "mov r2.w, c5.y",
            "mov oC0, r2",
            NULL,
        },
    },
};

static int emit(FILE *out, const struct shader *s, assemble_fn assemble) {
    char source[16384] = "";
    ID3DBlob *code = NULL, *errors = NULL;
    const unsigned char *bytes;
    SIZE_T size, i;
    HRESULT hr;
    unsigned line;

    for (line = 0; s->lines[line]; ++line) {
        strcat(source, s->lines[line]);
        strcat(source, "\n");
    }
    if (s->target)
        hr = D3DCompile(source, strlen(source), s->name, NULL, NULL, "main", s->target, 0, 0, &code, &errors);
    else
        hr = assemble(source, strlen(source), s->name, NULL, NULL, 0, &code, &errors);
    if (errors)
        fprintf(stderr, "%s: %s\n", s->name, (const char *)errors->lpVtbl->GetBufferPointer(errors));
    if (FAILED(hr) || !code) {
        fprintf(stderr, "%s: %s failed, hr=0x%08lx\n", s->name, s->target ? "D3DCompile" : "D3DAssemble", (unsigned long)hr);
        return 1;
    }
    if (!s->target && code->lpVtbl->GetBufferSize(code) % 4) {
        fprintf(stderr, "%s: D3DAssemble made %lu bytes, not whole tokens\n", s->name, (unsigned long)code->lpVtbl->GetBufferSize(code));
        code->lpVtbl->Release(code);
        return 1;
    }
    bytes = code->lpVtbl->GetBufferPointer(code);
    size = code->lpVtbl->GetBufferSize(code);
    fprintf(out, "\n/// %s\n///\n/// ```%s\n", s->doc, s->target ? "hlsl" : "text");
    for (line = 0; s->lines[line]; ++line)
        fprintf(out, "/// %s\n", s->lines[line]);
    if (s->target)
        fprintf(out, "/// ```\n///\n/// Compiled for `%s`.\n", s->target);
    else
        fprintf(out, "/// ```\n///\n/// Assembled.\n");
    if (s->target) {
        fprintf(out, "#[rustfmt::skip]\npub(super) static %s: [u8; %lu] = [", s->name, (unsigned long)size);
        for (i = 0; i < size; ++i)
            fprintf(out, "%s0x%02x,", i % 16 ? " " : "\n    ", bytes[i]);
    } else {
        // Direct3D 9 reads a shader as 32-bit tokens. The array's type keeps them aligned.
        fprintf(out, "#[rustfmt::skip]\npub(super) static %s: [u32; %lu] = [", s->name, (unsigned long)size / 4);
        for (i = 0; i + 3 < size; i += 4)
            fprintf(out, "%s0x%08lx,", i % 32 ? " " : "\n    ",
                    (unsigned long)bytes[i]
                    | (unsigned long)bytes[i + 1] << 8
                    | (unsigned long)bytes[i + 2] << 16
                    | (unsigned long)bytes[i + 3] << 24);
    }
    fprintf(out, "\n];\n");
    code->lpVtbl->Release(code);
    return 0;
}

int main(int argc, char **argv)
{
    HMODULE ntdll = GetModuleHandleA("ntdll.dll");
    const char *(CDECL *wine_version)(void) = (void *)GetProcAddress(ntdll, "wine_get_version");
    assemble_fn assemble = (assemble_fn)(void *)GetProcAddress(GetModuleHandleA("d3dcompiler_47.dll"), "D3DAssemble");
    FILE *out;
    unsigned i;
    int failed = 0;

    if (!assemble) {
        fprintf(stderr, "d3dcompiler_47.dll does not export D3DAssemble\n");
        return 1;
    }
    if (argc != 2) {
        fprintf(stderr, "usage: gen_shaders.exe <path of the file to write>\n");
        return 2;
    }
    out = fopen(argv[1], "wb");
    if (!out) {
        fprintf(stderr, "cannot write %s\n", argv[1]);
        return 1;
    }
    fprintf(out,
        "//! Generated by `tools/gen_shaders.c` (`just gen-shaders`). Do not edit.\n"
        "//!\n"
        "//! Bytecode of the shaders that scale the game's picture. These are used by the DXGI presenter ([`super::presenter`])\n"
        "//! and the scaling pass for Direct3D 9's own swap chains ([`super::scale_pass`]).\n"
        "//!\n"
        "//! The bytecode was generated from the source in each shader's documentation by `D3DCompile` and `D3DAssemble`\n"
        "//! of %s%s's `d3dcompiler_47.dll`.\n",
        wine_version ? "Wine " : "", wine_version ? wine_version() : "Microsoft");
    for (i = 0; i < sizeof shaders / sizeof *shaders; ++i)
        failed |= emit(out, &shaders[i], assemble);
    fclose(out);
    return failed;
}
