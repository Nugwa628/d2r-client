@echo off
setlocal
set "drive=%SystemDrive%"
if not "%~1"=="" set "drive=%~d1"

for /f "tokens=3" %%G in ('reg query HKLM\SOFTWARE\Microsoft\Cryptography /v MachineGuid /reg:64') do set "guid=%%G"
for /f "skip=1 delims=" %%L in ('vol %drive%') do set "line=%%L"

set "serial=%line:~-9%"
echo --machine-guid %guid% --volume-serial %serial:-=%
