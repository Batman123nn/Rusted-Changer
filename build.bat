@echo off
rem Builds everything into dist\: cs2-dumper, the menu and the game part.
setlocal
cd /d "%~dp0"
rem The submodule is a2x's linux branch, which cannot read the Windows game. This is from main.
set commit=1ad41d1083489663dfba419a0ca06cb2f9e27e96

if not exist cs2-dumper\Cargo.toml git submodule update --init cs2-dumper || exit /b 1
git -C cs2-dumper cat-file -e %commit% 2>nul || git -C cs2-dumper fetch --depth 1 origin %commit% || exit /b 1
git -C cs2-dumper checkout -q --detach %commit% || exit /b 1
rem Keeps the Windows commit out of "git status" and "git commit -a", so Linux keeps its own.
git config submodule.cs2-dumper.ignore all || exit /b 1

if not exist dist\offsets mkdir dist\offsets || exit /b 1
rem First, because it does not depend on the unfinished Windows port of the tool.
cargo build --release --manifest-path cs2-dumper\Cargo.toml --target-dir cs2-dumper\target || exit /b 1
copy /y cs2-dumper\target\release\cs2-dumper.exe dist\ >nul || exit /b 1
cargo build --release || exit /b 1
copy /y target\release\skinchanger.exe dist\ >nul || exit /b 1
copy /y target\release\skinchanger-core.exe dist\ >nul || exit /b 1
echo Start it with %cd%\dist\skinchanger.exe
