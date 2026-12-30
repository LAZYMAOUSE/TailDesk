# 自動更新的端對端測試。會真的安裝 / 移除 TailDesk 服務，只能在拋棄式的 CI 機器上執行。
if (-not $env:GITHUB_ACTIONS) { throw '只能在 GitHub Actions 執行' }
$ErrorActionPreference = 'Stop'
$inst = "$env:ProgramFiles\TailDesk"; $exe = "$inst\taildesk-host.exe"; $data = "$env:ProgramData\TailDesk"; $log = "$data\host.log"
$env:TAILDESK_UPDATE_BASE = 'http://127.0.0.1:8099'
$t = "$env:RUNNER_TEMP\upd"; $www = "$t\www"; New-Item -ItemType Directory -Force "$www\latest\download" | Out-Null

function Build($ver, $out) {
    if ($ver) { (Get-Content Cargo.toml -Raw) -replace '(?m)^version = ".+?"', "version = `"$ver`"" | Set-Content Cargo.toml -NoNewline }
    cargo build --release -p taildesk-host; if ($LASTEXITCODE) { throw 'build' }
    Copy-Item target\release\taildesk-host.exe $out
}
function Hash($f) { (Get-FileHash $f -Algorithm SHA256).Hash }
function Publish($ver, $file) {
    New-Item -ItemType Directory -Force "$www\download\v$ver" | Out-Null
    Copy-Item $file "$www\download\v$ver\taildesk-host.exe"
    @{ version = $ver; files = @{ 'taildesk-host.exe' = @{ size = (Get-Item $file).Length; sha256 = (Hash $file) } } } |
        ConvertTo-Json -Depth 5 | Set-Content "$www\latest\download\update.json"
}
function Wait-Until($what, $sec, $cond) {
    for ($i = 0; $i -lt $sec; $i++) { if (& $cond) { Write-Host "OK  $what (${i}s)"; return }; Start-Sleep 1 }
    throw "逾時：$what"
}
function Log-Has($text) { [bool](Select-String -Path $log -Pattern $text -SimpleMatch -Encoding utf8 -Quiet -ErrorAction SilentlyContinue) }
function Alive { try { (Invoke-WebRequest http://127.0.0.1:47300/ -TimeoutSec 3).StatusCode -eq 200 } catch { $false } }
function Assert($what, $ok) { if (-not $ok) { throw "失敗：$what" }; Write-Host "OK  $what" }

Build $null "$t\cur.exe"
Build '99.0.0' "$t\v99.exe"
$web = Start-Process python "-m http.server 8099 --bind 127.0.0.1 --directory `"$www`"" -PassThru -WindowStyle Hidden
try {
    $null | & "$t\cur.exe" --install --set-password ci-test-only
    Wait-Until '服務安裝後可連線' 40 { Alive }

    # 1. 新版是壞的（SHA 正確但不是能跑的 Host）→ 要換回舊版
    Publish '98.0.0' "$env:SystemRoot\System32\ping.exe"
    Wait-Until '壞掉的新版已換回' 150 { Log-Has 'v98.0.0 無法正常啟動，已換回' }
    Wait-Until '換回後可連線' 40 { Alive }
    Assert '安裝的是原本的版本' ((Hash $exe) -eq (Hash "$t\cur.exe"))
    Start-Sleep 12
    Assert '不再重試壞掉的版本' (@(Select-String -Path $log -Pattern '已下載 v98.0.0' -SimpleMatch -Encoding utf8).Count -eq 1)

    # 2. 有人連線時不更換
    $ws = [Net.WebSockets.ClientWebSocket]::new(); $none = [Threading.CancellationToken]::None
    $ws.ConnectAsync('ws://127.0.0.1:47300/ws', $none).Wait()
    $msg = [Text.Encoding]::UTF8.GetBytes('{"t":"auth","password":"ci-test-only","codecs":["h264"]}')
    $ws.SendAsync([ArraySegment[byte]]::new($msg), 'Text', $true, $none).Wait()
    Wait-Until '測試連線已建立' 10 { Log-Has '已連線（目前 1 個連線）' }
    Publish '99.0.0' "$t\v99.exe"
    Wait-Until '已下載新版' 40 { Log-Has '已下載 v99.0.0' }
    Start-Sleep 10
    Assert '連線中沒有換版' ((Hash $exe) -eq (Hash "$t\cur.exe"))
    $ws.Abort()

    # 3. 沒人連線後更新
    Wait-Until '已更新' 90 { Log-Has '已更新到 v99.0.0' }
    Assert '安裝的是新版' ((Hash $exe) -eq (Hash "$t\v99.exe"))
    Assert '新版代理程式在執行' (Log-Has '[agent] 啟動 v99.0.0')
    Assert '更新後可連線' (Alive)
    Assert '密碼不變' ((Get-Content "$data\host.json" -Raw | ConvertFrom-Json).password -eq 'ci-test-only')

    # 4. 剪貼簿：服務模式（SYSTEM）收到後，使用者要貼得上
    Add-Type -Namespace W -Name U -MemberDefinition '[DllImport("user32.dll")] public static extern bool IsClipboardFormatAvailable(uint f);'
    $ws = [Net.WebSockets.ClientWebSocket]::new()
    $ws.ConnectAsync('ws://127.0.0.1:47300/ws', $none).Wait()
    $ws.SendAsync([ArraySegment[byte]]::new($msg), 'Text', $true, $none).Wait()
    function Send-Clip([byte]$kind, [byte[]]$raw) {
        $ms = [IO.MemoryStream]::new(); $z = [IO.Compression.DeflateStream]::new($ms, [IO.Compression.CompressionLevel]::Fastest)
        $z.Write($raw, 0, $raw.Length); $z.Dispose(); $d = $ms.ToArray(); $half = [int]($d.Length / 2)
        foreach ($part in @(, [byte[]](@(2, $kind, 0) + $d[0..($half - 1)])) + @(, [byte[]](@(2, $kind, 1) + $d[$half..($d.Length - 1)]))) {
            $ws.SendAsync([ArraySegment[byte]]::new($part), 'Binary', $true, $none).Wait()
        }
    }
    Send-Clip 1 ([Text.Encoding]::UTF8.GetBytes('剪貼簿 test'))
    Wait-Until '文字貼得上' 10 { (Get-Clipboard -Raw) -eq '剪貼簿 test' }
    $dib = [byte[]]::new(44); $dib[0] = 40; $dib[4] = 1; $dib[8] = 1; $dib[12] = 1; $dib[14] = 32
    Send-Clip 2 $dib
    Wait-Until '圖片貼得上' 10 { [W.U]::IsClipboardFormatAvailable(8) -and -not [W.U]::IsClipboardFormatAvailable(13) }
    $ws.Abort()

    # 5. 完整移除
    $null | & $exe --uninstall   # 從安裝位置執行，程式要能刪掉自己
    Assert '服務已移除' (-not (Get-Service TailDesk -ErrorAction SilentlyContinue))
    Assert '設定與紀錄已刪除' (-not (Test-Path $data))
    Wait-Until '程式已刪除自己' 90 { -not (Test-Path $inst) }
} finally {
    if (Test-Path $log) { Write-Host '--- host.log'; Get-Content $log -Encoding utf8 }
    Stop-Process -Id $web.Id
}
