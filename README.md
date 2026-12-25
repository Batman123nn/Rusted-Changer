# RustChanger (CS2 skin changer)

A client-side skin changer for Counter-Strike 2 on Linux, written in Rust.

It works on Linux. The Windows port is not finished: `build.bat` builds cs2-dumper, then stops at the tool itself.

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

### Windows (unfinished)

Needs Git, Rust (`x86_64-pc-windows-msvc`) and Visual Studio Build Tools with
C++ and the Windows SDK.

```
.\build.bat
```

This builds cs2-dumper, then stops: the skin changer itself does not work on
Windows yet.
