param([switch]$WithPostgres)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$container = "consumer-rs-it-$([guid]::NewGuid().ToString('N'))"
$oldPassword = $env:RABBITMQ_DEFAULT_PASS
$oldTestUrl = $env:CONSUMER_TEST_AMQP_URL
$oldErlangArgs = $env:RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS
$env:RABBITMQ_DEFAULT_PASS = [guid]::NewGuid().ToString('N')
$env:RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS = '+S 2:2 +A 4'
$started = $false

try {
    docker run --rm --detach --name $container -p 127.0.0.1::5672 -e RABBITMQ_DEFAULT_USER=fixture -e RABBITMQ_DEFAULT_PASS -e RABBITMQ_DEFAULT_VHOST=consumer-integration -e RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS rabbitmq:4.1.8 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not start the disposable RabbitMQ container' }
    $started = $true

    $binding = docker port $container 5672/tcp
    if ($LASTEXITCODE -ne 0 -or $binding -notmatch '^127\.0\.0\.1:(\d+)$') {
        throw 'Expected a loopback-only RabbitMQ test listener'
    }
    $port = [int]$Matches[1]
    $ready = $false
    for ($attempt = 0; $attempt -lt 30; $attempt++) {
        $probe = [Net.Sockets.TcpClient]::new()
        try {
            $probe.Connect('127.0.0.1', $port)
            # Docker forwards the TCP port before RabbitMQ starts listening.
            $probe.GetStream().ReadTimeout = 1000
            $probe.GetStream().Write([byte[]](65, 77, 81, 80, 0, 0, 9, 1), 0, 8)
            $ready = $probe.GetStream().ReadByte() -eq 1
        } catch [IO.IOException], [Net.Sockets.SocketException] {
            $ready = $false
        } finally {
            $probe.Dispose()
        }
        if ($ready) { break }
        Start-Sleep -Seconds 1
    }
    if (!$ready) { throw 'The disposable RabbitMQ listener did not become ready' }
    $env:CONSUMER_TEST_AMQP_URL = "amqp://fixture:$($env:RABBITMQ_DEFAULT_PASS)@127.0.0.1:$port/consumer-integration"
    cargo +1.88.0 test --manifest-path (Join-Path $repo 'rust/Cargo.toml') --locked --test rabbitmq -- --ignored
    if ($LASTEXITCODE -ne 0) { throw 'RabbitMQ integration tests failed' }
    if ($WithPostgres) {
        & (Join-Path $PSScriptRoot 'run-postgres.ps1')
    }
} finally {
    if ($started) { docker stop $container | Out-Null }
    $env:RABBITMQ_DEFAULT_PASS = $oldPassword
    $env:CONSUMER_TEST_AMQP_URL = $oldTestUrl
    $env:RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS = $oldErlangArgs
}
