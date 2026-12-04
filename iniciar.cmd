@echo off
setlocal
cd /d "%~dp0"
if exist "src-tauri\target\release\wild-island.exe" goto ejecutar
where node.exe >nul 2>nul
if errorlevel 1 (
  echo Falta Node.js. Instala la version LTS desde https://nodejs.org/
  pause
  exit /b 1
)
where cargo.exe >nul 2>nul
if errorlevel 1 (
  echo Falta Rust. Instala Rust desde https://rustup.rs/
  pause
  exit /b 1
)
if not exist node_modules (
  call npm.cmd ci
  if errorlevel 1 (
    pause
    exit /b 1
  )
)
call npm.cmd run tauri build -- --no-bundle
if errorlevel 1 (
  pause
  exit /b 1
)
:ejecutar
start "" "%~dp0src-tauri\target\release\wild-island.exe"
