# RustChanger (CS2 skin changer)

A client-side skin changer for Counter-Strike 2 on Linux and Windows, written in Rust.

It works on Linux and Windows.

## Get it

```
git clone --recurse-submodules https://github.com/Batman123nn/Rusted-Changer.git
cd Rusted-Changer
```

## Build
### Linux

Needs Git, Rust and a Wayland desktop.

```
./build.sh
```
This builds everything into `dist/`. It uses `sudo` to let cs2-dumper and the
game part read other programs' memory.

### Windows

Needs Git, Rust (`x86_64-pc-windows-msvc`) and Visual Studio Build Tools with
C++ and the Windows SDK.

```
.\build.bat
```

This builds everything into `dist\`. Start CS2 with `-insecure` and in
borderless windowed mode, so the menu can show above it, then run
`dist\skinchanger.exe`. Insert shows and hides the menu.
