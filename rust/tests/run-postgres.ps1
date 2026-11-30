$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$container = "consumer-rs-pg-$([guid]::NewGuid().ToString('N'))"
$oldPassword = $env:POSTGRES_PASSWORD
$oldTestUrl = $env:CONSUMER_TEST_POSTGRES_URL
$env:POSTGRES_PASSWORD = [guid]::NewGuid().ToString('N')
$started = $false

try {
    docker run --rm --detach --name $container -p 127.0.0.1::5432 -e POSTGRES_USER=fixture -e POSTGRES_PASSWORD -e POSTGRES_DB=consumer_integration postgres:16.11-alpine | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not start disposable PostgreSQL' }
    $started = $true

    for ($attempt = 0; $attempt -lt 30; $attempt++) {
        docker exec $container pg_isready -q -h 127.0.0.1 -U fixture -d consumer_integration 2>$null
        if ($LASTEXITCODE -eq 0) { break }
        Start-Sleep -Seconds 1
    }
    if ($LASTEXITCODE -ne 0) { throw 'The disposable PostgreSQL server did not become ready' }
    $binding = docker port $container 5432/tcp
    if ($LASTEXITCODE -ne 0 -or $binding -notmatch '^127\.0\.0\.1:(\d+)$') {
        throw 'Expected a loopback-only PostgreSQL listener'
    }
    $env:CONSUMER_TEST_POSTGRES_URL = "postgresql://fixture:$($env:POSTGRES_PASSWORD)@127.0.0.1:$($Matches[1])/consumer_integration"
    cargo +1.88.0 test --manifest-path (Join-Path $repo 'rust/Cargo.toml') --locked --test postgres -- --ignored
    if ($LASTEXITCODE -ne 0) { throw 'PostgreSQL integration tests failed' }
} finally {
    if ($started) { docker stop $container | Out-Null }
    $env:POSTGRES_PASSWORD = $oldPassword
    $env:CONSUMER_TEST_POSTGRES_URL = $oldTestUrl
}
