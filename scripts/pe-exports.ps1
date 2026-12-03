# A 32-bit export of a 64-bit PE file, read from its export table (the file is
# only read, never loaded). Dot-sourced by package.ps1 and dev-build.ps1.
function Get-PeExportU32([string]$Path, [string]$Name) {
    $b = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($b, 0x3c)
    $opt = $pe + 24
    if ([BitConverter]::ToUInt16($b, $opt) -ne 0x20b) { throw "$Path is not a 64-bit PE" }
    $sections = $opt + [BitConverter]::ToUInt16($b, $pe + 20)
    $count = [BitConverter]::ToUInt16($b, $pe + 6)
    $offset = {
        param([uint32]$rva)
        for ($i = 0; $i -lt $count; $i++) {
            $s = $sections + 40 * $i
            $va = [BitConverter]::ToUInt32($b, $s + 12); $size = [BitConverter]::ToUInt32($b, $s + 8)
            if ($rva -ge $va -and $rva -lt $va + $size) { return $rva - $va + [BitConverter]::ToUInt32($b, $s + 20) }
        }
        throw "RVA $rva of $Path is in no section"
    }
    $dir = & $offset ([BitConverter]::ToUInt32($b, $opt + 112))
    $names = [BitConverter]::ToUInt32($b, $dir + 24)
    $funcs = & $offset ([BitConverter]::ToUInt32($b, $dir + 28))
    $nameTable = & $offset ([BitConverter]::ToUInt32($b, $dir + 32))
    $ordinals = & $offset ([BitConverter]::ToUInt32($b, $dir + 36))
    for ($i = 0; $i -lt $names; $i++) {
        $n = & $offset ([BitConverter]::ToUInt32($b, $nameTable + 4 * $i))
        $end = [Array]::IndexOf($b, [byte]0, [int]$n)
        if ([Text.Encoding]::ASCII.GetString($b, $n, $end - $n) -eq $Name) {
            $ord = [BitConverter]::ToUInt16($b, $ordinals + 2 * $i)
            $rva = [BitConverter]::ToUInt32($b, $funcs + 4 * $ord)
            return [BitConverter]::ToUInt32($b, (& $offset $rva))
        }
    }
    throw "$Path exports no $Name"
}
