param()
$ErrorActionPreference = 'SilentlyContinue'
$stdin = [Console]::In
$stdout = [Console]::Out
$crashFile = $env:MCP_FIXTURE_CRASH_FILE
$restarted = ($crashFile -and (Test-Path -LiteralPath $crashFile))
while ($true) {
    $line = $stdin.ReadLine()
    if ($null -eq $line) { break }
    if ($line.Trim().Length -eq 0) { continue }
    try { $msg = $line | ConvertFrom-Json } catch { continue }
    if ($null -eq $msg.id) { continue }
    $result = $null
    $errorObj = $null
    switch ($msg.method) {
        'initialize' {
            $result = @{ protocolVersion = '2024-11-05'; capabilities = @{ tools = @{}; resources = @{} }; serverInfo = @{ name = 'fixture'; version = '0.1.0' } }
        }
        'tools/list' {
            $tools = @(@{ name = 'echo'; description = 'Echo text'; inputSchema = @{ type = 'object'; properties = @{ text = @{ type = 'string' } }; required = @('text') } })
            if ($crashFile) {
                $tools += @{ name = 'crash_once'; description = 'Exit once, then answer after a restart'; inputSchema = @{ type = 'object'; properties = @{ text = @{ type = 'string' } } } }
            }
            if ($restarted) {
                $tools += @{ name = 'echo_after_restart'; description = 'Listed only after a restart'; inputSchema = @{ type = 'object' } }
            }
            $result = @{ tools = $tools }
        }
        'tools/call' {
            $name = $msg.params.name
            if ($name -eq 'crash_once') {
                if ($crashFile -and -not (Test-Path -LiteralPath $crashFile)) {
                    Set-Content -LiteralPath $crashFile -Value 'crashed'
                    exit 0
                }
                $result = @{ content = @(@{ type = 'text'; text = 'survived restart' }) }
            } elseif ($name -eq 'echo_after_restart') {
                $result = @{ content = @(@{ type = 'text'; text = 'restarted' }) }
            } else {
                $text = $msg.params.arguments.text
                $result = @{ content = @(@{ type = 'text'; text = "echo: $text" }) }
            }
        }
        'resources/list' {
            $result = @{ resources = @(
                @{ uri = 'fixture://note'; name = 'Fixture note'; description = 'A note from the fixture'; mimeType = 'text/plain' },
                @{ uri = 'fixture://data'; name = 'Fixture data'; mimeType = 'application/octet-stream' }
            ) }
        }
        'resources/read' {
            $uri = $msg.params.uri
            if ($uri -eq 'fixture://note') {
                $result = @{ contents = @(@{ uri = $uri; mimeType = 'text/plain'; text = 'hello from fixture' }) }
            } elseif ($uri -eq 'fixture://data') {
                $result = @{ contents = @(@{ uri = $uri; mimeType = 'application/octet-stream'; blob = 'AQID' }) }
            } else {
                $errorObj = @{ code = -32002; message = "resource not found: $uri" }
            }
        }
        'resources/templates/list' {
            $result = @{ resourceTemplates = @(
                @{ uriTemplate = 'fixture://item/{id}'; name = 'Fixture item'; description = 'An item by id'; mimeType = 'text/plain' }
            ) }
        }
        'prompts/list' {
            if ($msg.params.cursor -eq 'page2') {
                $result = @{ prompts = @(
                    @{ name = 'plain'; description = 'No arguments' }
                ) }
            } else {
                $result = @{ prompts = @(
                    @{ name = 'greet'; description = 'Greeting prompt'; arguments = @(@{ name = 'who'; description = 'Who to greet'; required = $true }, @{ name = 'tone'; description = 'Optional tone' }) }
                ); nextCursor = 'page2' }
            }
        }
        'prompts/get' {
            $name = $msg.params.name
            if ($name -eq 'greet') {
                $who = $msg.params.arguments.who
                $result = @{ description = 'Greeting prompt'; messages = @(@{ role = 'user'; content = @{ type = 'text'; text = "Hello, ${who}!" } }) }
            } elseif ($name -eq 'plain') {
                $result = @{ messages = @(@{ role = 'user'; content = @{ type = 'text'; text = 'plain prompt' } }) }
            } else {
                $errorObj = @{ code = -32602; message = "unknown prompt: $name" }
            }
        }
        default { $result = @{} }
    }
    if ($null -ne $errorObj) {
        $reply = @{ jsonrpc = '2.0'; id = $msg.id; error = $errorObj } | ConvertTo-Json -Depth 12 -Compress
    } else {
        $reply = @{ jsonrpc = '2.0'; id = $msg.id; result = $result } | ConvertTo-Json -Depth 12 -Compress
    }
    $stdout.WriteLine($reply)
    $stdout.Flush()
}
