@echo off
rem Start Rave in TURBO mode from the repo checkout.
set RAVE_TURBO=1
start "" "%~dp0dist\Rave\Rave.exe" %*
