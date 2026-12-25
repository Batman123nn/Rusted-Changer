# CS2 skin changer

For local bot matches and `-insecure` servers only: it refuses to touch CS2 unless the game was started with `-insecure`.

It works on Linux. The Windows port is not finished: `build.bat` builds cs2-dumper, then stops at the tool itself.

## Get it

    git clone --recurse-submodules <address of this repository>

## Build

- Linux: `./build.sh`, then start `dist/skinchanger` and press Insert. It asks for the sudo password once per changed program.
- Windows: `build.bat`. Needs Git, Rust (`x86_64-pc-windows-msvc`) and Visual Studio Build Tools with C++ and the Windows SDK.

Both scripts fetch and build [cs2-dumper](https://github.com/a2x/cs2-dumper). The submodule is its `linux` branch; `build.bat` switches it to a commit from `main`.
