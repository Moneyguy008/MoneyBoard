@echo off
rem Builds a single self-contained MoneyBoard.exe (mic hook baked in, no VC++ runtime needed).
rem Needs Rust + Visual Studio (C++ workload, includes CMake + Ninja).
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if not exist "%VSWHERE%" (
  echo ERROR: Visual Studio not found. Install Visual Studio with the "Desktop development with C++" workload.
  exit /b 1
)
rem newest-first list; use the first install that has the C++ build tools
set "VSDIR="
for /f "usebackq tokens=*" %%i in (`"%VSWHERE%" -all -prerelease -products * -property installationPath`) do (
  if not defined VSDIR if exist "%%i\VC\Auxiliary\Build\vcvars64.bat" set "VSDIR=%%i"
)
if not defined VSDIR (
  echo ERROR: no Visual Studio install with C++ tools found.
  exit /b 1
)
call "%VSDIR%\VC\Auxiliary\Build\vcvars64.bat" >nul 2>nul
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
cd /d "%~dp0"
cargo build --release -p moneyboard_apo %*
if errorlevel 1 exit /b 1
set "MB_APO_DLL=%~dp0target\release\moneyboard_apo.dll"
cargo build --release -p moneyboard %*
if errorlevel 1 exit /b 1
copy /y target\release\MoneyBoard.exe MoneyBoard.exe >nul
if errorlevel 1 (
  echo ERROR: couldn't replace MoneyBoard.exe - close MoneyBoard and run build.cmd again
  exit /b 1
)
if exist moneyboard_apo.dll del moneyboard_apo.dll
echo Built MoneyBoard.exe (single file)
