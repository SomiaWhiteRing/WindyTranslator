# -*- mode: python ; coding: utf-8 -*-

from pathlib import Path
import runpy
import shutil

repo_root = Path(SPECPATH)
build_info = runpy.run_path(str(repo_root / 'scripts' / 'generate_build_info.py'))['write_build_info'](repo_root)
pack_rtp = runpy.run_path(str(repo_root / 'scripts' / 'pack_rtp.py'))['pack_rtp_collection']
rtp_collection = pack_rtp(repo_root / 'modules' / 'RTPCollection')
module_data = [
    (str(path), f'modules/{path.name}' if path.is_dir() else 'modules')
    for path in sorted((repo_root / 'modules').iterdir())
    if path.name not in ('RTPCollection', 'PictureScan')
]
module_data.append((str(rtp_collection), 'modules/RTPCollection'))
module_data.extend(
    (str(path), 'modules/PictureScan')
    for path in sorted((repo_root / 'modules' / 'PictureScan').iterdir())
    if path.is_file()
)

a = Analysis(
    ['main.py'],
    pathex=[],
    binaries=[],
    datas=module_data + [
        ('assets/icon.ico', 'assets'),
        ('build/windy-core/windy-core-licenses.txt', 'licenses'),
        ('build/windy-desktop/desktop-licenses.txt', 'licenses'),
        (str(build_info), '.')
    ],
    hiddenimports=[
        'core._windy_core',
        'difflib',  # Imported by the external proofreading tool.
        'google.genai',
        'google.genai.types',
        'google.api_core.exceptions',
        'openai',
        'rubymarshal',
        'rubymarshal.reader',
        'rubymarshal.writer',
        'rubymarshal.classes',
        'rubymarshal.constants',
        'rubymarshal.utils',
        'winrt.windows.data.xml.dom',
        'winrt.windows.ui.notifications',
        'pythoncom',
        'win32com.shell.shell',
        'win32com.shell.shellcon',
        'win32com.propsys.propsys',
        'win32com.propsys.pscon',
        'openpyxl',
    ],
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[
        # Not used by this app; excluding avoids PyInstaller failing on
        # incomplete Qt plugin installations in the global environment.
        'PyQt5',
        # Picture translation reads PNG, BMP and XYZ; don't bundle libavif.
        'PIL.AvifImagePlugin',
        'PIL._avif',
        # Task notification identity uses pythoncom/Shell, not PythonWin's MFC GUI.
        'win32ui',
        'pywin',
    ],
    noarchive=False,
    optimize=0,
)
pyz = PYZ(a.pure)

exe = EXE(
    pyz,
    a.scripts,
    [],
    exclude_binaries=True,
    name='WindyBackend',
    contents_directory='.',
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=True,
    console=True,
    icon='assets/icon.ico',
    disable_windowed_traceback=False,
    argv_emulation=False,
    target_arch=None,
    codesign_identity=None,
    entitlements_file=None,
)
coll = COLLECT(
    exe,
    a.binaries,
    a.datas,
    strip=False,
    upx=True,
    upx_exclude=[],
    name='WindyTranslator',
)

# Place the Python runtime and its task host together. Keep the updater's
# existing manifest layout and WindyTranslator.exe as the only entry point.
distribution = Path(coll.name)
payload = list(distribution.iterdir())
runtime = distribution / '_internal'
runtime.mkdir()
for item in payload:
    item.rename(runtime / item.name)
shutil.copyfile(repo_root / 'WindyTranslator.exe', distribution / 'WindyTranslator.exe')
