param([Parameter(Mandatory)][string]$ExePath)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $ExePath).Path
$root = Join-Path ([IO.Path]::GetTempPath()) ("LibraryBooks-smoke-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $root | Out-Null
$process = $null
try {
    $configPath = Join-Path $root 'config.json'
    $libraryPath = Join-Path $root 'library'
    $database = Join-Path $root 'library.sqlite'
    & "$PSScriptRoot\New-Config.ps1" -ConfigPath $configPath -LibraryPath $libraryPath -DatabasePath $database
    $config = Get-Content -LiteralPath $configPath -Raw | ConvertFrom-Json
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try { $port = $listener.LocalEndpoint.Port } finally { $listener.Stop() }
    $config.listen = "127.0.0.1:$port"
    [IO.File]::WriteAllText($configPath, ($config | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
    $process = Start-Process -FilePath $exe -ArgumentList @('--config', ('"' + $configPath + '"')) -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $root 'stdout.log') -RedirectStandardError (Join-Path $root 'stderr.log')
    $headers = @{ Authorization = "Bearer $($config.token)" }
    $base = "http://$($config.listen)/api/v1"
    $ready = $false
    for ($i = 0; $i -lt 30; $i++) {
        if ($process.HasExited) { throw "Service exited: $($process.ExitCode)" }
        try {
            $health = Invoke-RestMethod "$base/health" -Headers $headers -TimeoutSec 2
            if ($health.status -eq 'ok') { $ready = $true; break }
        } catch { Start-Sleep -Seconds 1 }
    }
    if (!$ready) { throw 'Service did not become ready' }
    try {
        $null = Invoke-RestMethod "$base/health" -TimeoutSec 3
        throw 'Expected unauthorized response'
    } catch {
        if (!$_.Exception.Response -or [int]$_.Exception.Response.StatusCode -ne 401) { throw }
    }
    $sample = Join-Path $root 'smoke.fb2'
    $xml = '<?xml version="1.0" encoding="UTF-8"?><FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0"><description><title-info><genre>sf</genre><author><first-name>Test</first-name><last-name>Author</last-name></author><book-title>Smoke Library Book</book-title></title-info></description><body><section><p>Smoke test text.</p></section></body></FictionBook>'
    [IO.File]::WriteAllText($sample, $xml, [Text.UTF8Encoding]::new($false))
    $body = @{ path = $sample } | ConvertTo-Json
    $import = Invoke-RestMethod "$base/import" -Method Post -Headers $headers -ContentType 'application/json' -Body $body
    if ($import.imported -ne 1 -or $import.failed -ne 0) { throw "Import failed: $($import | ConvertTo-Json -Compress)" }
    $duplicate = Invoke-RestMethod "$base/import" -Method Post -Headers $headers -ContentType 'application/json' -Body $body
    if ($duplicate.duplicates -ne 1 -or $duplicate.imported -ne 0) { throw 'Deduplication failed' }
    $books = @(Invoke-RestMethod "$base/books?q=Smoke" -Headers $headers)
    if ($books.Count -ne 1 -or $books[0].metadata.title -ne 'Smoke Library Book') { throw 'Search or metadata failed' }
    $id = $books[0].id
    $page = Invoke-RestMethod "$base/books/$id/page?index=0" -Headers $headers
    if ($page.text -notmatch 'Smoke test text') { throw 'Reader text failed' }
    $progress = Invoke-RestMethod "$base/books/$id/progress" -Headers $headers
    $update = @{ page = 0; revision = $progress.revision } | ConvertTo-Json
    $saved = Invoke-RestMethod "$base/books/$id/progress" -Headers $headers -Method Put -ContentType 'application/json' -Body $update
    if ($saved.revision -ne ($progress.revision + 1)) { throw 'Progress revision failed' }
    $stored = @(Get-ChildItem -LiteralPath $libraryPath -Filter '*.fb2' -File)
    if ($stored.Count -ne 1 -or !(Test-Path -LiteralPath $sample)) { throw 'Library copy or source preservation failed' }
    Write-Host 'API smoke test passed.'
} catch {
    foreach ($log in @('stdout.log','stderr.log')) {
        $path = Join-Path $root $log
        if (Test-Path -LiteralPath $path) { Get-Content -LiteralPath $path }
    }
    throw
} finally {
    if ($process -and !$process.HasExited) { Stop-Process -Id $process.Id -Force; $process.WaitForExit() }
}
