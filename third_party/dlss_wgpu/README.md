# dlss_wgpu, cut down

A copy of [dlss_wgpu](https://github.com/bevyengine/dlss_wgpu) 6.0.1, by the
Bevy contributors (MIT or Apache-2.0, see the two licence files). It has
nothing of NVIDIA's inside: building it takes NVIDIA's DLSS SDK
(`DLSS_SDK`) and the Vulkan headers (`VULKAN_SDK`), each under its own
licence, and only `pz-gpu`'s `dlss` feature builds it.

What changes from the original:

- Only DLSS Super Resolution: without Ray Reconstruction, whose library is
  not shipped and whose absence made the original refuse everything.
- It looks for `nvngx_dlss.dll` next to the program only, and does not ask
  NVIDIA's servers for a newer one.
- With `PZ_NGX_LOG` set, what NVIDIA's libraries log goes to the standard
  error.
- Letting go of it does not panic if the card was lost.
- A `wrapper.h` with only the headers it uses.
