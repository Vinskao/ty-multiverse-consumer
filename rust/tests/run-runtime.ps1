# End-to-end runtime tests (tests/runtime.rs): disposable RabbitMQ and PostgreSQL
# on loopback-only random ports with one-time passwords. The PostgreSQL container
# is paused and unpaused by the outage and shutdown tests.
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$suffix = [guid]::NewGuid().ToString('N')
$mq = "consumer-rs-mq-$suffix"
$pg = "consumer-rs-pg-$suffix"
$saved = @{}
foreach ($name in 'RABBITMQ_DEFAULT_PASS', 'POSTGRES_PASSWORD', 'CONSUMER_TEST_AMQP_URL', 'CONSUMER_TEST_POSTGRES_URL', 'CONSUMER_TEST_PG_CONTAINER', 'RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS') {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
}
$env:RABBITMQ_DEFAULT_PASS = [guid]::NewGuid().ToString('N')
$env:POSTGRES_PASSWORD = [guid]::NewGuid().ToString('N')
$env:RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS = '+S 2:2 +A 4'
$started = @()

function Get-LoopbackPort($container, $port) {
    $binding = docker port $container "$port/tcp"
    if ($LASTEXITCODE -ne 0 -or $binding -notmatch '^127\.0\.0\.1:(\d+)$') { throw "Expected a loopback-only listener for $container" }
    [int]$Matches[1]
}

try {
    docker run --rm --detach --name $mq -p 127.0.0.1::5672 -e RABBITMQ_DEFAULT_USER=fixture -e RABBITMQ_DEFAULT_PASS -e RABBITMQ_DEFAULT_VHOST=consumer-integration -e RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS rabbitmq:4.1.8 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not start the disposable RabbitMQ container' }
    $started += $mq
    docker run --rm --detach --name $pg -p 127.0.0.1::5432 -e POSTGRES_USER=fixture -e POSTGRES_PASSWORD -e POSTGRES_DB=consumer_integration postgres:16.11-alpine | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not start disposable PostgreSQL' }
    $started += $pg

    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        docker exec $pg pg_isready -q -h 127.0.0.1 -U fixture -d consumer_integration 2>$null
        $pgReady = $LASTEXITCODE -eq 0
        docker exec $mq rabbitmq-diagnostics -q check_port_connectivity 2>$null | Out-Null
        $mqReady = $LASTEXITCODE -eq 0
        if ($pgReady -and $mqReady) { break }
        Start-Sleep -Seconds 1
    }
    if (!($pgReady -and $mqReady)) { throw 'Disposable RabbitMQ / PostgreSQL did not become ready' }

    $env:CONSUMER_TEST_AMQP_URL = "amqp://fixture:$($env:RABBITMQ_DEFAULT_PASS)@127.0.0.1:$(Get-LoopbackPort $mq 5672)/consumer-integration"
    $env:CONSUMER_TEST_POSTGRES_URL = "postgresql://fixture:$($env:POSTGRES_PASSWORD)@127.0.0.1:$(Get-LoopbackPort $pg 5432)/consumer_integration"
    $env:CONSUMER_TEST_PG_CONTAINER = $pg
    cargo +1.88.0 test --manifest-path (Join-Path $repo 'rust/Cargo.toml') --locked --test runtime -- --ignored --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw 'Runtime end-to-end tests failed' }
} finally {
    foreach ($container in $started) {
        docker unpause $container 2>$null | Out-Null
        docker stop $container | Out-Null
    }
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
}
