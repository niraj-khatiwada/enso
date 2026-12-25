# Enso sidebar material

Based on gpui-fast-macos 0.1.22 from crates.io. The license is in LICENSE.

In src/window.rs, the blurred window uses NSVisualEffectMaterial::Sidebar.
The updateLayer override keeps the system tint and saturation. The upstream
layer cleanup is retained separately to make future updates easy to compare.
