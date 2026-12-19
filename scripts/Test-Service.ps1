param([Parameter(Mandatory)][string]$ExePath,[switch]$Scm)
$ErrorActionPreference = 'Stop'

function Read-JsonArray([string]$Json) {
    # Invoke-RestMethod can return a JSON array as one pipeline object, even for [].
    # Decode explicitly and preserve exactly one array, not its pipeline enumeration.
    $rows = ConvertFrom-Json -InputObject $Json -NoEnumerate
    if ($rows -isnot [array]) { throw 'Expected a JSON array from API' }
    return ,$rows
}

function Get-ApiArray([string]$Uri, [hashtable]$Headers) {
    $response = Invoke-WebRequest -Uri $Uri -Headers $Headers -TimeoutSec 30
    $rows = Read-JsonArray -Json $response.Content
    return ,$rows
}

# Fail early if the PowerShell runtime changes array enumeration semantics.
foreach ($fixture in @(
    @{ json = '[]'; count = 0 },
    @{ json = '[{"id":"one"}]'; count = 1 },
    @{ json = '[{"id":"one"},{"id":"two"}]'; count = 2 }
)) {
    $rows = Read-JsonArray -Json $fixture.json
    if ($rows -isnot [array] -or $rows.Count -ne $fixture.count) {
        throw "JSON array decoder regression: $($fixture.json)"
    }
}
if ($Scm -and $env:GITHUB_ACTIONS -ne 'true') { throw 'SCM smoke test is restricted to the disposable GitHub Actions runner.' }
$exe = (Resolve-Path -LiteralPath $ExePath).Path
$baseDirectory = if ($Scm) { $env:ProgramData } else { [IO.Path]::GetTempPath() }
$root = Join-Path $baseDirectory ("LibraryBooks smoke " + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $root | Out-Null
$process = $null
$registered = $false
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
    if ($Scm) {
        if (Get-Service PersonalBookLibrary -ErrorAction SilentlyContinue) { throw 'Test service already exists' }
        # Test the shipped installer in Windows PowerShell 5.1, not a separate sc.exe command in pwsh.
        $registered = $true
        & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PSScriptRoot\Install-Service.ps1" -ExePath $exe -DataPath $root
        if ($LASTEXITCODE -ne 0) { throw 'Windows PowerShell service installation failed' }
        $installed = Get-CimInstance Win32_Service -Filter "Name='PersonalBookLibrary'"
        $installedExe = Join-Path $env:ProgramFiles 'PersonalBookLibrary\library-service.exe'
        $expected = '"' + $installedExe + '" --service --config "' + $configPath + '"'
        if ($installed.PathName -ne $expected -or $installed.StartName -ne 'NT AUTHORITY\LocalService' -or $installed.StartMode -ne 'Auto') {
            throw 'SCM executable path, service account or startup mode mismatch'
        }
        if ((Get-Service PersonalBookLibrary).Status -ne 'Running') { throw 'SCM service is not running' }
    } else {
        $process = Start-Process -FilePath $exe -ArgumentList @('--config', ('"' + $configPath + '"')) -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $root 'stdout.log') -RedirectStandardError (Join-Path $root 'stderr.log')
    }
    $headers = @{ Authorization = "Bearer $($config.token)" }
    $base = "http://$($config.listen)/api/v1"
    $ready = $false
    for ($i = 0; $i -lt 30; $i++) {
        if ($process -and $process.HasExited) { throw "Service exited: $($process.ExitCode)" }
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
    $xml = '<?xml version="1.0" encoding="UTF-8"?><FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink"><description><title-info><genre>sf</genre><author><first-name>Test</first-name><last-name>Author</last-name></author><book-title>Smoke Library Book</book-title></title-info></description><body><section><title><p>First chapter</p></title><p>Smoke test text.</p><image l:href="#pic"/></section></body><binary id="pic">iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jY2sAAAAASUVORK5CYII=</binary></FictionBook>'
    [IO.File]::WriteAllText($sample, $xml, [Text.UTF8Encoding]::new($false))
    $body = @{ path = $sample } | ConvertTo-Json
    $import = Invoke-RestMethod "$base/import" -Method Post -Headers $headers -ContentType 'application/json' -Body $body
    if ($import.imported -ne 1 -or $import.failed -ne 0) { throw "Import failed: $($import | ConvertTo-Json -Compress)" }
    $duplicate = Invoke-RestMethod "$base/import" -Method Post -Headers $headers -ContentType 'application/json' -Body $body
    if ($duplicate.duplicates -ne 1 -or $duplicate.imported -ne 0) { throw 'Deduplication failed' }
    $books = Get-ApiArray -Uri "$base/books?q=Smoke" -Headers $headers
    if ($books.Count -ne 1 -or $books[0].metadata.title -ne 'Smoke Library Book') { throw 'Search or metadata failed' }
    $id = $books[0].id
    $page = Invoke-RestMethod "$base/books/$id/page?index=0" -Headers $headers
    if ($page.text -notmatch 'Smoke test text') { throw 'Reader text failed' }
    $chapters = Invoke-RestMethod "$base/books/$id/chapters" -Headers $headers
    if (!$chapters.indexed -or $chapters.items[0].title -ne 'First chapter') { throw 'Chapter extraction failed' }
    if (@($page.illustrations).Count -ne 1) { throw 'Illustration indexing failed' }
    $image = Invoke-WebRequest "$base/books/$id/illustrations/0" -Headers $headers
    if ($image.StatusCode -ne 200 -or $image.Headers['Content-Type'] -notmatch 'image/png') { throw 'Illustration delivery failed' }
    $progress = Invoke-RestMethod "$base/books/$id/progress" -Headers $headers
    $update = @{ page = 0; revision = $progress.revision } | ConvertTo-Json
    $saved = Invoke-RestMethod "$base/books/$id/progress" -Headers $headers -Method Put -ContentType 'application/json' -Body $update
    if ($saved.revision -ne ($progress.revision + 1)) { throw 'Progress revision failed' }
    $stored = @(Get-ChildItem -LiteralPath $libraryPath -Filter '*.fb2' -File)
    if ($stored.Count -ne 1 -or !(Test-Path -LiteralPath $sample)) { throw 'Library copy or source preservation failed' }
    $epub = Join-Path $root 'sample.epub'
    $archive = [IO.Compression.ZipFile]::Open($epub, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $entries = @{
            'META-INF/container.xml' = '<container><rootfiles><rootfile full-path="OPS/content.opf"/></rootfiles></container>'
            'OPS/content.opf' = '<package><metadata><title>Smoke EPUB</title></metadata><manifest><item id="chapter" href="Chapter%201.xhtml"/></manifest><spine><itemref idref="chapter"/></spine></package>'
            'OPS/Chapter 1.xhtml' = '<html><body><h1>EPUB chapter</h1><p>EPUB smoke text.</p></body></html>'
        }
        foreach ($entry in $entries.GetEnumerator()) {
            $writer = [IO.StreamWriter]::new($archive.CreateEntry($entry.Key).Open(), [Text.UTF8Encoding]::new($false))
            try { $writer.Write($entry.Value) } finally { $writer.Dispose() }
        }
    } finally { $archive.Dispose() }
    $zip = Join-Path $root 'books.zip'
    Compress-Archive -LiteralPath $sample,$epub -DestinationPath $zip
    $job = Invoke-RestMethod "$base/imports" -Method Post -Headers $headers -ContentType 'application/json' -Body (@{path=$zip} | ConvertTo-Json)
    if (!$job.id) { throw 'Missing import job id' }
    for ($i = 0; $i -lt 60; $i++) {
        $job = Invoke-RestMethod "$base/imports/$($job.id)" -Headers $headers
        if ($job.status -in @('completed','failed','cancelled')) { break }
        Start-Sleep -Milliseconds 250
    }
    if ($job.status -ne 'completed' -or $job.imported -ne 1 -or $job.duplicates -ne 1 -or $job.failed -ne 0) { throw "ZIP background import failed: $($job | ConvertTo-Json -Compress)" }
    $epubBook = Get-ApiArray -Uri "$base/books?q=Smoke%20EPUB" -Headers $headers
    if ($epubBook.Count -ne 1) { throw 'EPUB search failed' }
    $epubPage = Invoke-RestMethod "$base/books/$($epubBook[0].id)/page?index=0" -Headers $headers
    if ($epubPage.text -notmatch 'EPUB smoke text') { throw 'EPUB extraction failed' }
    $history = Get-ApiArray -Uri "$base/imports" -Headers $headers
    if ($history.Count -lt 1 -or $history[0].id -ne $job.id) { throw 'Job history failed' }
    $invalidJob = Invoke-RestMethod "$base/imports" -Method Post -Headers $headers -ContentType 'application/json' -Body (@{path=(Join-Path $root 'missing.fb2')} | ConvertTo-Json)
    for ($i = 0; $i -lt 60; $i++) {
        $invalidJob = Invoke-RestMethod "$base/imports/$($invalidJob.id)" -Headers $headers
        if ($invalidJob.status -in @('completed','failed','cancelled')) { break }
        Start-Sleep -Milliseconds 250
    }
    if ($invalidJob.status -ne 'failed' -or !$invalidJob.error) { throw 'Invalid import source was not reported' }
    $compact = Get-ApiArray -Uri "$base/books?q=Smoke&letter=S&sort=title&compact=true&limit=1" -Headers $headers
    if ($compact.Count -ne 1 -or $compact[0].metadata.title -ne 'Smoke EPUB') { throw 'Compact alphabet catalog failed' }
    $filtered = Get-ApiArray -Uri "$base/books?format=fb2&compact=true" -Headers $headers
    if ($filtered.Count -ne 1 -or $filtered[0].id -ne $id) { throw 'Format filter failed' }
    $reading = Get-ApiArray -Uri "$base/books?reading=true&compact=true" -Headers $headers
    if ($reading.Count -ne 1 -or $reading[0].id -ne $id) { throw 'Reading list failed' }
    $finished = Invoke-RestMethod "$base/books/$id/reading" -Method Put -Headers $headers -ContentType 'application/json' -Body '{"status":"finished"}'
    if ($finished.status -ne 'finished') { throw 'Finished status response mismatch' }
    $detail = Invoke-RestMethod "$base/books/$id" -Headers $headers
    if ($detail.reading_status -ne 'finished' -or $detail.revision -ne $saved.revision -or $detail.page -ne $saved.page) {
        throw 'Finishing a book did not preserve reading status and progress'
    }
    $allBooks = Get-ApiArray -Uri "$base/books" -Headers $headers
    if ($allBooks.Count -ne 2 -or $id -notin $allBooks.id) { throw 'Finished book must remain in the catalog' }
    foreach ($compactMode in @('true','false')) {
        $reading = Get-ApiArray -Uri "$base/books?reading=true&compact=$compactMode" -Headers $headers
        if ($reading.Count -ne 0) { throw "Finished book remains in reading list (compact=$compactMode): $($reading | ConvertTo-Json -Compress -Depth 5)" }
    }
    $reopened = Invoke-RestMethod "$base/books/$id/reading" -Method Put -Headers $headers -ContentType 'application/json' -Body '{"status":"reading"}'
    $reading = Get-ApiArray -Uri "$base/books?reading=true" -Headers $headers
    if ($reopened.status -ne 'reading' -or $reading.Count -ne 1 -or $reading[0].id -ne $id) { throw 'Reopening a finished book failed' }
    $renamed = Join-Path $root 'disguised.fb2'
    Copy-Item -LiteralPath $epub -Destination $renamed
    $result = Invoke-RestMethod "$base/import" -Method Post -Headers $headers -ContentType 'application/json' -Body (@{path=$renamed} | ConvertTo-Json)
    if ($result.duplicates -ne 1 -or $result.failed -ne 0) { throw 'Disguised EPUB detection failed' }
    $broken = Join-Path $root 'broken.fb2'
    [IO.File]::WriteAllText($broken, '<FictionBook><description><title-info><book-title>Recovered smoke</book-title></title-info></description><body><section><p>Broken &shy; text <emphasis>here</p>', [Text.UTF8Encoding]::new($false))
    $result = Invoke-RestMethod "$base/import" -Method Post -Headers $headers -ContentType 'application/json' -Body (@{path=$broken} | ConvertTo-Json)
    if ($result.imported -ne 1 -or $result.recovered -ne 1 -or $result.failed -ne 0) { throw "FB2 recovery failed: $($result | ConvertTo-Json -Compress)" }
    Write-Host 'API smoke test passed.'
} catch {
    foreach ($log in @('stdout.log','stderr.log')) {
        $path = Join-Path $root $log
        if (Test-Path -LiteralPath $path) { Get-Content -LiteralPath $path }
    }
    throw
} finally {
    if ($process -and !$process.HasExited) { Stop-Process -Id $process.Id -Force; $process.WaitForExit() }
    if ($registered -and (Get-Service PersonalBookLibrary -ErrorAction SilentlyContinue)) {
        & "$PSScriptRoot\Remove-Service.ps1"
    }
}
