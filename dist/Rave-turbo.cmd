@echo off
rem Start Rave in TURBO mode: extra aggressive Chromium speed flags
rem (renderer sandbox off, IPC flood limit off, faster raster path).
rem Use for raw speed; standard Rave-fast.cmd keeps the sandbox on.
set RAVE_TURBO=1
start "" "%~dp0Rave\Rave.exe" %*