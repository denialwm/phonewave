# flatpak-gl-denial

Flathub's Mesa (`org.freedesktop.Platform.GL.default`) runs neither the
Mali-G78 nor the Adreno 722, so Flatpak apps fall back to llvmpipe and render
on the CPU. `org.freedesktop.Platform.GL.denial` is mesa-denial for the
Flatpak runtimes: the same `_commit` and `_patches` as
`../mesa-denial/PKGBUILD`, the same drivers (freedreno, Turnip, panfrost), no
LLVM. It ships as the optional package `flatpak-gl-denial`, not in
`packages/phonewave`, since Flatpak is not in the image. It retires with
mesa-denial, once Flathub's Mesa runs the phones.

## Layout

The package installs the extension as an unmaintained one, a plain directory
Flatpak uses as the extension's files without a repository or deploy:

    /var/lib/flatpak/extension/org.freedesktop.Platform.GL.denial/aarch64/1.4/

Its branch is `1.4`, which the GL extension point lists beside the runtime's
own branch (`versions = 26.08;26.08-extra;1.4` on 26.08, the same on 25.08),
so one build serves every runtime branch. Flatpak mounts the directory at
`/usr/lib/aarch64-linux-gnu/GL/denial` in the sandbox, and merges its
`glvnd/egl_vendor.d`, `vulkan/icd.d`, `lib/dri` and `lib/gbm` into the
extension point's own:

| In the extension | What |
|---|---|
| `lib/libEGL_mesa.so.0`, `libGLX_mesa.so.0`, `libgallium-*.so`, `libgbm.so.1` | Mesa, from the build |
| `lib/libvulkan_freedreno.so` | Turnip, from the build |
| `lib/dri/*_dri.so`, `lib/gbm/dri_gbm.so` | Gallium and GBM loaders, from the build |
| `share/drirc.d/*.conf` | Mesa's driver defaults, from the build |
| `share/licenses/mesa/license.rst` | Mesa's `docs/license.rst` |
| `glvnd/egl_vendor.d/40_mesa_denial.json` | glvnd's EGL vendor: this directory's file |
| `vulkan/icd.d/freedreno_icd.json` | Vulkan ICD: this directory's file |

Both JSON files name their library by its absolute path inside the mount, as
GL.default's do, so the loaders never pick another extension's library of the
same name. The vendor file sorts before GL.default's `50_mesa.json`, should
both ever be mounted. The ICD's `api_version` is what Mesa generates at
mesa-denial's `_commit`; it changes with the commit.

The build sets Meson's `--prefix /usr/lib/aarch64-linux-gnu/GL/denial`
`--libdir lib`: Mesa compiles its GBM backend and DRI search paths in, and a
copy of the extension under another name lost GBM. A build against the
oldest runtime branch's SDK runs on the newer ones: one against 25.08's ran
on 26.08.

## Selecting it

`FLATPAK_GL_DRIVERS=denial` replaces Flatpak's own list (`default`, `host`),
so GL.default is no longer mounted. Without the extension installed, that
leaves apps with no EGL at all, so the variable ships in this package, not
in phonewave-system, in two files:

- `60-flatpak-gl-denial.conf`, installed to `/usr/lib/environment.d/`: for
  what the user's systemd manager starts.
- `denial.service.conf`, installed to
  `/usr/lib/systemd/system/denial.service.d/flatpak-gl-denial.conf`: apps
  that Denial's launcher starts inherit deniald's environment, which comes
  from `denial.service`, a system unit; environment.d never reaches it.

An SSH shell gets neither: `export FLATPAK_GL_DRIVERS=denial` there before
`flatpak run`.
