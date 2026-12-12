@echo off
setlocal
cd /d "%~dp0.."
for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VSROOT=%%i"
if not defined VSROOT exit /b 1
call "%VSROOT%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
if not exist build\picture-scan mkdir build\picture-scan
if not exist modules\PictureScan mkdir modules\PictureScan
cl /nologo /std:c++17 /O2 /GL /EHsc /MT /LD core\engines\native\picture_scan.cpp /Fo:build\picture-scan\picture_scan.obj /link /LTCG /OUT:modules\PictureScan\picture_scan.dll /IMPLIB:build\picture-scan\picture_scan.lib
