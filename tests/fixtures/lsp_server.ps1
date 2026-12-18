$ErrorActionPreference = 'Stop'
$stdin = [Console]::OpenStandardInput()
$stdout = [Console]::OpenStandardOutput()

function Read-Line {
    $bytes = New-Object System.Collections.Generic.List[byte]
    while ($true) {
        $b = $stdin.ReadByte()
        if ($b -lt 0) {
            if ($bytes.Count -eq 0) { return $null }
            break
        }
        if ($b -eq 10) { break }
        if ($b -ne 13) { $bytes.Add([byte]$b) }
    }
    return [System.Text.Encoding]::UTF8.GetString($bytes.ToArray())
}

function Read-Message {
    $length = 0
    while ($true) {
        $line = Read-Line
        if ($null -eq $line) { return $null }
        if ($line -eq '') { break }
        $parts = $line -split ':', 2
        if ($parts.Count -eq 2 -and $parts[0].Trim().ToLower() -eq 'content-length') {
            $length = [int]$parts[1].Trim()
        }
    }
    if ($length -le 0) { return $null }
    $buffer = New-Object byte[] $length
    $offset = 0
    while ($offset -lt $length) {
        $read = $stdin.Read($buffer, $offset, $length - $offset)
        if ($read -le 0) { return $null }
        $offset += $read
    }
    return [System.Text.Encoding]::UTF8.GetString($buffer)
}

function Write-Message($obj) {
    $json = $obj | ConvertTo-Json -Depth 12 -Compress
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($json)
    $header = [System.Text.Encoding]::ASCII.GetBytes("Content-Length: $($bytes.Length)`r`n`r`n")
    $stdout.Write($header, 0, $header.Length)
    $stdout.Write($bytes, 0, $bytes.Length)
    $stdout.Flush()
}

while ($true) {
    $raw = Read-Message
    if ($null -eq $raw) { break }
    try { $msg = $raw | ConvertFrom-Json } catch { continue }
    $method = $msg.method
    if ($method -eq 'exit') { break }
    if ($method -eq 'initialize') {
        Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = @{ capabilities = @{ textDocumentSync = 1 }; serverInfo = @{ name = 'fixture'; version = '0.1.0' } } }
        continue
    }
    if ($method -eq 'shutdown') {
        Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = $null }
        continue
    }
    if ($method -eq 'textDocument/definition') {
        $uri = $msg.params.textDocument.uri
        if ([int]$msg.params.position.line -eq 9) {
            Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = $null }
            continue
        }
        Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = @(@{
            uri = $uri
            range = @{ start = @{ line = 0; character = 4 }; end = @{ line = 0; character = 8 } }
        }) }
        continue
    }
    if ($method -eq 'textDocument/references') {
        $uri = $msg.params.textDocument.uri
        Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = @(
            @{ uri = $uri; range = @{ start = @{ line = 0; character = 0 }; end = @{ line = 0; character = 2 } } },
            @{ uri = $uri; range = @{ start = @{ line = 1; character = 0 }; end = @{ line = 1; character = 2 } } }
        ) }
        continue
    }
    if ($method -eq 'textDocument/hover') {
        Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = @{
            contents = @{ kind = 'markdown'; value = 'fn main() -> ()' }
            range = @{ start = @{ line = 0; character = 0 }; end = @{ line = 0; character = 2 } }
        } }
        continue
    }
    if ($method -eq 'textDocument/documentSymbol') {
        Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = @(
            @{
                name = 'main'
                kind = 12
                range = @{ start = @{ line = 0; character = 0 }; end = @{ line = 0; character = 12 } }
                selectionRange = @{ start = @{ line = 0; character = 3 }; end = @{ line = 0; character = 7 } }
                children = @(
                    @{
                        name = 'x'
                        kind = 13
                        range = @{ start = @{ line = 0; character = 8 }; end = @{ line = 0; character = 9 } }
                        selectionRange = @{ start = @{ line = 0; character = 8 }; end = @{ line = 0; character = 9 } }
                    }
                )
            },
            @{
                name = 'other'
                kind = 12
                range = @{ start = @{ line = 1; character = 0 }; end = @{ line = 1; character = 13 } }
                selectionRange = @{ start = @{ line = 1; character = 3 }; end = @{ line = 1; character = 8 } }
            }
        ) }
        continue
    }
    if ($method -eq 'textDocument/rename') {
        $uri = $msg.params.textDocument.uri
        if ([int]$msg.params.position.line -eq 9) {
            Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = $null }
            continue
        }
        $newName = $msg.params.newName
        $changes = @{}
        $changes[$uri] = @(
            @{ range = @{ start = @{ line = 0; character = 3 }; end = @{ line = 0; character = 7 } }; newText = $newName },
            @{ range = @{ start = @{ line = 1; character = 3 }; end = @{ line = 1; character = 8 } }; newText = $newName }
        )
        Write-Message @{ jsonrpc = '2.0'; id = $msg.id; result = @{ changes = $changes } }
        continue
    }
    if ($method -eq 'textDocument/didOpen' -or $method -eq 'textDocument/didChange') {
        $uri = $msg.params.textDocument.uri
        Write-Message @{
            jsonrpc = '2.0'
            method = 'textDocument/publishDiagnostics'
            params = @{
                uri = $uri
                diagnostics = @(@{
                    range = @{ start = @{ line = 0; character = 0 }; end = @{ line = 0; character = 5 } }
                    severity = 2
                    source = 'fixture'
                    message = 'fixture diagnostic'
                })
            }
        }
    }
}
