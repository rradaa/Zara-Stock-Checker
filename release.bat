@echo off
chcp 65001 > nul
setlocal EnableDelayedExpansion

cd /d "%~dp0"

echo ========================================
echo   Zara Stock Checker - GitHub Release
echo ========================================
echo.

set /p "VERSION=Yeni surum numarasi (ornek 1.0.4): "
set "VERSION=%VERSION:v=%"
set "VERSION=%VERSION:V=%"
set "VERSION=%VERSION: =%"

if "%VERSION%"=="" (
    echo [HATA] Surum numarasi bos birakilamaz.
    pause
    exit /b 1
)

set /p "NOTES=Release notu (bos birakilirsa otomatik olusturulur): "
if "%NOTES%"=="" set "NOTES=Release v%VERSION%"

echo.
echo [1/4] Cargo.toml surumu %VERSION% yapiliyor...
powershell -NoProfile -Command "(Get-Content 'Cargo.toml') -replace '^version = \".*\"', 'version = \"%VERSION%\"' | Set-Content 'Cargo.toml' -Encoding UTF8"
if errorlevel 1 (
    echo [HATA] Cargo.toml guncellenemedi.
    pause
    exit /b 1
)

echo.
echo [2/4] Release derlemesi aliniyor (cargo build --release)...
cargo build --release
if errorlevel 1 (
    echo [HATA] Derleme basarisiz oldu.
    pause
    exit /b 1
)

if not exist "target\release\zara-stock-checker.exe" (
    echo [HATA] target\release\zara-stock-checker.exe bulunamadi.
    pause
    exit /b 1
)

echo.
echo [3/4] Git commit, tag ve push yapiliyor...
git add -A
git commit -m "Release v%VERSION%: %NOTES%"
git tag -f "v%VERSION%"
git push origin main
if errorlevel 1 (
    echo [UYARI] git push origin main basarisiz oldu. Git giris bilgilerinizi kontrol edin.
    pause
    exit /b 1
)
git push origin "v%VERSION%" --force
if errorlevel 1 (
    echo [UYARI] git push origin v%VERSION% basarisiz oldu.
    pause
    exit /b 1
)

echo.
echo [4/4] GitHub Release olusturuluyor ve .exe yukleniyor...
set "GH_BIN=gh"
where gh > nul 2>&1
if errorlevel 1 (
    if exist "C:\Program Files\GitHub CLI\gh.exe" (
        set "GH_BIN=C:\Program Files\GitHub CLI\gh.exe"
    ) else (
        echo [UYARI] 'gh' (GitHub CLI) bulunamadi. Tag ve kod push edildi; release'i GitHub'dan acabilir veya gh CLI kurabilirsiniz.
        pause
        exit /b 0
    )
)

"%GH_BIN%" release create "v%VERSION%" "target\release\zara-stock-checker.exe" --title "v%VERSION%" --notes "%NOTES%"
if errorlevel 1 (
    echo [HATA] GitHub release olusturulamadi.
    pause
    exit /b 1
)

echo.
echo ========================================
echo   TAMAMLANDI: v%VERSION% yayinlandi!
echo ========================================
pause
