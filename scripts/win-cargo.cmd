@echo off
rem Run cargo on Windows with what MuPDF's bindings (mupdf-sys, via bindgen)
rem need, e.g. `scripts\win-cargo test -p nib-tablet -- --ignored screenshots`.
rem
rem - The Visual Studio developer environment: msbuild builds MuPDF, and clang
rem   finds the MSVC C headers through INCLUDE.
rem - LIBCLANG_PATH: the LLVM install (winget install LLVM.LLVM), whose
rem   libclang ships the headers bindgen needs; other copies may not.
rem - max_align_t: MSVC's C headers don't define it, but the mupdf crate
rem   asserts against it, so bindgen gets it from a forced include.
rem
rem The environment is the same every run, so cargo doesn't rebuild MuPDF.
rem Plain cargo works for crates without MuPDF, or for nib-tablet with
rem `--no-default-features --features simulator`. A batch file, not
rem PowerShell, because PowerShell drops a `--` passed to a script.
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
for /f "usebackq tokens=*" %%i in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%i"
if not defined VS (
    echo win-cargo: Visual Studio with the C++ tools not found 1>&2
    exit /b 1
)
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
if not defined LIBCLANG_PATH set "LIBCLANG_PATH=%ProgramFiles%\LLVM\bin"
if not exist "%LIBCLANG_PATH%\libclang.dll" (
    echo win-cargo: libclang not found; install LLVM ^(winget install LLVM.LLVM^) or set LIBCLANG_PATH 1>&2
    exit /b 1
)
set "HDR=%~dp0msvc-max-align.h"
set "BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_msvc=-include %HDR:\=/%"
cargo %*
