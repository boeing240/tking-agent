param()
$ErrorActionPreference = 'SilentlyContinue'
$stdin = [Console]::In
$stdout = [Console]::Out
while ($true) {
    $line = $stdin.ReadLine()
    if ($null -eq $line) { break }
    if ($line.Trim().Length -eq 0) { continue }
    try { $msg = $line | ConvertFrom-Json } catch { continue }
    if ($null -eq $msg.id) { continue }
    $result = $null
    switch ($msg.method) {
        'initialize' {
            $result = @{ protocolVersion = '2024-11-05'; capabilities = @{ tools = @{} }; serverInfo = @{ name = 'fixture'; version = '0.1.0' } }
        }
        'tools/list' {
            $result = @{ tools = @(@{ name = 'echo'; description = 'Echo text'; inputSchema = @{ type = 'object'; properties = @{ text = @{ type = 'string' } }; required = @('text') } }) }
        }
        'tools/call' {
            $text = $msg.params.arguments.text
            $result = @{ content = @(@{ type = 'text'; text = "echo: $text" }) }
        }
        default { $result = @{} }
    }
    $reply = @{ jsonrpc = '2.0'; id = $msg.id; result = $result } | ConvertTo-Json -Depth 12 -Compress
    $stdout.WriteLine($reply)
    $stdout.Flush()
}
