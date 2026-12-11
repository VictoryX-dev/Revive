# Scans the repository (or a package folder) for material that must never be
# published: committed binaries and archives, key and certificate files,
# secrets and tokens, user-profile paths and, from a private pattern list that
# is kept out of the repository, names that must not appear in it.
#
#   scripts\check-restricted.ps1                      # the git tree: tracked and untracked, not ignored
#   scripts\check-restricted.ps1 -Path dist\pkg       # a folder (an unpacked package)
#   scripts\check-restricted.ps1 -CommitRange A..B    # also commit messages and identities
#
# Rules come from three places:
#   scripts\restricted\patterns.txt   public, committed: generic families
#   -PrivatePatternsFile / $env:RESTRICTED_PATTERNS
#                                     private, never committed: families that
#                                     would spell a restricted name (same format)
#   -TokenHashFile / $env:RESTRICTED_TOKEN_SHA256
#                                     SHA-256 (hex) of lower-cased word tokens
#                                     ([a-z0-9_-]{4,}), one per line, optionally
#                                     "family<TAB>hash"
# Exemptions: scripts\restricted\allow.txt ("family<TAB>path regex").
#
# A hit prints the path, the line and the family, never the matched text.
# Exit codes: 0 clean (review-level hits are listed but pass), 1 at least one
# failing hit, 2 the check could not run (a missing or malformed rule file,
# -RequirePrivate without private rules).
[CmdletBinding()]
param(
    [string]$Path,
    [string]$CommitRange,
    [string]$PatternsFile,
    [string]$AllowFile,
    [string]$PrivatePatternsFile = $env:RESTRICTED_PATTERNS_FILE,
    [string]$TokenHashFile = $env:RESTRICTED_TOKEN_SHA256_FILE,
    # A regex the author and committer e-mail of every commit in -CommitRange
    # must match (the project's public identity).
    [string]$AllowedEmail = $env:RESTRICTED_ALLOWED_EMAIL,
    # Fail (exit 2) when no private patterns or token hashes were supplied:
    # for builds that publish.
    [switch]$RequirePrivate,
    [int]$MaxHitsPerFile = 20
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $PatternsFile) { $PatternsFile = Join-Path $root 'scripts\restricted\patterns.txt' }
if (-not $AllowFile) { $AllowFile = Join-Path $root 'scripts\restricted\allow.txt' }

function Stop-Check([string]$why) {
    Write-Host "check-restricted: cannot run: $why" -ForegroundColor Red
    exit 2
}

Add-Type -Language CSharp -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;

public class RestrictedRule {
    public string Family; public string Kind; public string Level; public Regex Pattern;
}
public class RestrictedHit {
    public string Path; public int Line; public string Family; public string Level;
}
public static class RestrictedScanner {
    static readonly Regex Token = new Regex("[a-z0-9_-]{4,}", RegexOptions.Compiled);
    static readonly Dictionary<string, string> TokenCache = new Dictionary<string, string>();

    static int LineOf(string text, int index) {
        int line = 1;
        for (int i = 0; i < index && i < text.Length; i++) if (text[i] == '\n') line++;
        return line;
    }
    static string Sha(string s) {
        using (SHA256 h = SHA256.Create()) {
            byte[] d = h.ComputeHash(Encoding.UTF8.GetBytes(s));
            StringBuilder b = new StringBuilder(64);
            foreach (byte x in d) b.Append(x.ToString("x2"));
            return b.ToString();
        }
    }
    // Rules of `kind`, skipping the families `exempt` names for this path.
    public static List<RestrictedHit> Scan(string path, string text, RestrictedRule[] rules, string kind,
                                           HashSet<string> exempt, Dictionary<string, string> tokens, int max) {
        List<RestrictedHit> hits = new List<RestrictedHit>();
        foreach (RestrictedRule r in rules) {
            if (r.Kind != kind || exempt.Contains(r.Family) || exempt.Contains("*")) continue;
            int n = 0;
            for (Match m = r.Pattern.Match(text); m.Success && n < max; m = m.NextMatch(), n++) {
                RestrictedHit h = new RestrictedHit();
                h.Path = path; h.Line = LineOf(text, m.Index); h.Family = r.Family; h.Level = r.Level;
                hits.Add(h);
            }
        }
        if (tokens != null && tokens.Count > 0 && kind != "path") {
            string lower = text.ToLowerInvariant();
            HashSet<string> seen = new HashSet<string>();
            int n = 0;
            for (Match m = Token.Match(lower); m.Success && n < max; m = m.NextMatch()) {
                if (!seen.Add(m.Value)) continue;
                string hash;
                if (!TokenCache.TryGetValue(m.Value, out hash)) { hash = Sha(m.Value); TokenCache[m.Value] = hash; }
                string family;
                if (tokens.TryGetValue(hash, out family) && !exempt.Contains(family) && !exempt.Contains("*")) {
                    RestrictedHit h = new RestrictedHit();
                    h.Path = path; h.Line = LineOf(lower, m.Index); h.Family = family; h.Level = "fail";
                    hits.Add(h); n++;
                }
            }
        }
        return hits;
    }
    public static bool IsBinary(byte[] bytes) {
        int n = Math.Min(bytes.Length, 8192);
        for (int i = 0; i < n; i++) if (bytes[i] == 0) return true;
        return false;
    }
    // The printable runs of a binary, as ASCII and as UTF-16LE, joined by
    // newlines, so text rules (paths) apply to what a binary embeds.
    public static string Strings(byte[] b) {
        StringBuilder all = new StringBuilder();
        StringBuilder run = new StringBuilder();
        for (int i = 0; i <= b.Length; i++) {
            bool p = i < b.Length && b[i] >= 0x20 && b[i] < 0x7f;
            if (p) { run.Append((char)b[i]); continue; }
            if (run.Length >= 6) all.Append(run.ToString()).Append('\n');
            run.Length = 0;
        }
        for (int i = 0; i + 1 <= b.Length; i += 2) {
            bool p = i + 1 < b.Length && b[i + 1] == 0 && b[i] >= 0x20 && b[i] < 0x7f;
            if (p) { run.Append((char)b[i]); continue; }
            if (run.Length >= 6) all.Append(run.ToString()).Append('\n');
            run.Length = 0;
        }
        return all.ToString();
    }
}
'@

function Read-Rules([string]$file, [string]$text) {
    $rules = @()
    $lines = if ($file) { Get-Content -LiteralPath $file -Encoding UTF8 } else { $text -split "`r?`n" }
    $n = 0
    foreach ($line in $lines) {
        $n++
        if ($line -match '^\s*(#|$)') { continue }
        # Fields are separated by a tab, or by two or more spaces (the regex,
        # last, may hold single spaces).
        $parts = if ($line -match "`t") { $line -split "`t" } else { [regex]::Split($line.Trim(), '\s{2,}', 5) }
        if ($parts.Count -ne 5) { Stop-Check "$(if ($file) { $file } else { 'private patterns' }) line ${n}: want family, kind, level, case, regex separated by tabs" }
        $family, $kind, $level, $case, $regex = $parts
        if ($kind -notin 'content', 'path', 'binary', 'commit') { Stop-Check "line ${n}: kind '$kind' is not content, path, binary or commit" }
        if ($level -notin 'fail', 'review') { Stop-Check "line ${n}: level '$level' is not fail or review" }
        $options = [Text.RegularExpressions.RegexOptions]'Compiled, Multiline'
        if ($case -eq 'i') { $options = $options -bor [Text.RegularExpressions.RegexOptions]::IgnoreCase }
        elseif ($case -ne 'cs') { Stop-Check "line ${n}: case '$case' is not i or cs" }
        try { $pattern = [regex]::new($regex, $options) } catch { Stop-Check "line ${n}: bad regex ($($_.Exception.Message))" }
        $r = New-Object RestrictedRule
        $r.Family = $family; $r.Kind = $kind; $r.Level = $level; $r.Pattern = $pattern
        $rules += $r
    }
    , $rules
}

if (-not (Test-Path -LiteralPath $PatternsFile)) { Stop-Check "no pattern file $PatternsFile" }
$rules = Read-Rules $PatternsFile $null
# Telegram: every link fails except the one official community URL in
# scripts\restricted\telegram-official.txt (one non-comment line). The rule
# applies to text and to the strings built binaries embed.
$telegramFile = Join-Path $root 'scripts\restricted\telegram-official.txt'
if (-not (Test-Path -LiteralPath $telegramFile)) { Stop-Check "no $telegramFile" }
$official = @(Get-Content -LiteralPath $telegramFile -Encoding UTF8 | Where-Object { $_ -notmatch '^\s*(#|$)' } | ForEach-Object { $_.Trim() })
if ($official.Count -ne 1) { Stop-Check "$telegramFile must hold exactly one non-comment line" }
$channel = [regex]::Match($official[0], '^https://t\.me/([A-Za-z0-9_]{4,})/?$')
$allowed = if ($channel.Success) { '(?!' + [regex]::Escape($channel.Groups[1].Value) + '(?![A-Za-z0-9_]))' }
           elseif ($official[0] -eq 'FILL-IN-AT-MERGE') { '' }
           else { Stop-Check "$telegramFile`: '$($official[0])' is not https://t.me/<channel> (or FILL-IN-AT-MERGE)" }
$tg = New-Object RestrictedRule
$tg.Family = 'telegram-link'; $tg.Kind = 'binary'; $tg.Level = 'fail'
$tg.Pattern = [regex]::new('(?:\bt|\btelegram)\.(?:me|dog)/(?:s/|joinchat/|\+)?' + $allowed + '[A-Za-z0-9_+-]+', 'Compiled, IgnoreCase')
$rules += $tg

# Fluxer: every fluxer.gg invite link fails except the one official community
# URL in scripts\restricted\fluxer-official.txt (one non-comment line).
$fluxerFile = Join-Path $root 'scripts\restricted\fluxer-official.txt'
if (-not (Test-Path -LiteralPath $fluxerFile)) { Stop-Check "no $fluxerFile" }
$officialFluxer = @(Get-Content -LiteralPath $fluxerFile -Encoding UTF8 | Where-Object { $_ -notmatch '^\s*(#|$)' } | ForEach-Object { $_.Trim() })
if ($officialFluxer.Count -ne 1) { Stop-Check "$fluxerFile must hold exactly one non-comment line" }
$fluxerInvite = [regex]::Match($officialFluxer[0], '^https://fluxer\.gg/([A-Za-z0-9_-]{3,})/?$')
$allowedFluxer = if ($fluxerInvite.Success) { '(?!' + [regex]::Escape($fluxerInvite.Groups[1].Value) + '(?![A-Za-z0-9_-]))' }
                 elseif ($officialFluxer[0] -eq 'FILL-IN-AT-MERGE') { '' }
                 else { Stop-Check "$fluxerFile`: '$($officialFluxer[0])' is not https://fluxer.gg/<invite> (or FILL-IN-AT-MERGE)" }
$fx = New-Object RestrictedRule
$fx.Family = 'fluxer-link'; $fx.Kind = 'binary'; $fx.Level = 'fail'
$fx.Pattern = [regex]::new('\bfluxer\.gg/' + $allowedFluxer + '[A-Za-z0-9_-]+', 'Compiled, IgnoreCase')
$rules += $fx

$private = 0
if ($PrivatePatternsFile) {
    if (-not (Test-Path -LiteralPath $PrivatePatternsFile)) { Stop-Check "no private pattern file $PrivatePatternsFile" }
    $more = Read-Rules $PrivatePatternsFile $null; $rules += $more; $private += $more.Count
}
if ($env:RESTRICTED_PATTERNS) {
    $more = Read-Rules $null $env:RESTRICTED_PATTERNS; $rules += $more; $private += $more.Count
}
$tokens = New-Object 'System.Collections.Generic.Dictionary[string,string]'
$hashLines = @()
if ($TokenHashFile) {
    if (-not (Test-Path -LiteralPath $TokenHashFile)) { Stop-Check "no token hash file $TokenHashFile" }
    $hashLines += Get-Content -LiteralPath $TokenHashFile
}
if ($env:RESTRICTED_TOKEN_SHA256) { $hashLines += $env:RESTRICTED_TOKEN_SHA256 -split "[`r`n,; ]+" }
foreach ($l in $hashLines) {
    if ($l -match '^\s*(#|$)') { continue }
    $f, $h = if ($l -match "`t") { $l -split "`t", 2 } else { 'restricted-token', $l }
    $h = $h.Trim().ToLower()
    if ($h -notmatch '^[0-9a-f]{64}$') { Stop-Check 'a token hash is not 64 hex digits' }
    $tokens[$h] = $f.Trim()
}
if ($RequirePrivate -and $private -eq 0 -and $tokens.Count -eq 0) {
    Stop-Check 'no private patterns and no token hashes (RESTRICTED_PATTERNS, RESTRICTED_TOKEN_SHA256): a publishing build must check the name families too'
}

# Exemptions: family -> path regexes. The rule files themselves are exempt
# from every family (they hold the patterns).
$allow = @()
if (Test-Path -LiteralPath $AllowFile) {
    foreach ($line in Get-Content -LiteralPath $AllowFile -Encoding UTF8) {
        if ($line -match '^\s*(#|$)') { continue }
        $parts = if ($line -match "`t") { $line -split "`t" } else { [regex]::Split($line.Trim(), '\s{2,}', 2) }
        if ($parts.Count -ne 2) { Stop-Check "$AllowFile`: want family<TAB>path regex: $line" }
        $allow += , @($parts[0], [regex]::new($parts[1], 'IgnoreCase'))
    }
}
$allow += , @('*', [regex]::new('^scripts/restricted/', 'IgnoreCase'))
function Get-Exempt([string]$rel) {
    $set = New-Object 'System.Collections.Generic.HashSet[string]'
    foreach ($a in $allow) { if ($a[1].IsMatch($rel)) { [void]$set.Add($a[0]) } }
    , $set
}

# What to scan: relative paths with forward slashes.
if ($Path) {
    # Through the folder's own DirectoryInfo, so every path below starts with
    # exactly its path (a short 8.3 or a long form, whichever was given).
    $folder = New-Object IO.DirectoryInfo ((Resolve-Path -LiteralPath $Path).Path)
    if (-not $folder.Exists) { Stop-Check "no folder $Path" }
    $base = $folder.FullName.TrimEnd('\')
    $files = $folder.GetFiles('*', [IO.SearchOption]::AllDirectories) |
        ForEach-Object { $_.FullName.Substring($base.Length + 1).Replace('\', '/') }
    $mode = "folder $base"
} else {
    $base = $root
    $files = @(git -C $root ls-files --cached --others --exclude-standard) | Where-Object { Test-Path -LiteralPath (Join-Path $root $_) -PathType Leaf }
    if ($LASTEXITCODE -ne 0) { Stop-Check 'git ls-files failed' }
    $mode = "git tree $root"
}

$rulesArray = [RestrictedRule[]]$rules
$hits = New-Object 'System.Collections.Generic.List[RestrictedHit]'
$scanned = 0
foreach ($rel in $files) {
    $exempt = Get-Exempt $rel
    foreach ($h in [RestrictedScanner]::Scan($rel, $rel, $rulesArray, 'path', $exempt, $null, 1)) { $h.Line = 0; $hits.Add($h) }
    $full = Join-Path $base $rel
    $bytes = [IO.File]::ReadAllBytes($full)
    $scanned++
    if ([RestrictedScanner]::IsBinary($bytes)) {
        if (-not ($exempt.Contains('binary') -or $exempt.Contains('*'))) {
            $h = New-Object RestrictedHit; $h.Path = $rel; $h.Line = 0; $h.Family = 'binary'; $h.Level = 'fail'; $hits.Add($h)
        }
        $text = [RestrictedScanner]::Strings($bytes)
        foreach ($h in [RestrictedScanner]::Scan($rel, $text, $rulesArray, 'binary', $exempt, $null, $MaxHitsPerFile)) { $h.Line = 0; $hits.Add($h) }
        continue
    }
    $text = [Text.Encoding]::UTF8.GetString($bytes)
    foreach ($h in [RestrictedScanner]::Scan($rel, $text, $rulesArray, 'content', $exempt, $tokens, $MaxHitsPerFile)) { $hits.Add($h) }
    # What a binary must not embed, text must not hold either.
    foreach ($h in [RestrictedScanner]::Scan($rel, $text, $rulesArray, 'binary', $exempt, $null, $MaxHitsPerFile)) { $hits.Add($h) }
}

if ($CommitRange) {
    $log = git -C $root log --format='%H%x1f%ae%x1f%ce%x1f%B%x1e' $CommitRange
    if ($LASTEXITCODE -ne 0) { Stop-Check "git log $CommitRange failed" }
    $none = New-Object 'System.Collections.Generic.HashSet[string]'
    foreach ($entry in (($log -join "`n") -split [char]0x1e)) {
        $f = $entry.Trim() -split [char]0x1f
        if ($f.Count -lt 4) { continue }
        $id = "commit $($f[0].Substring(0, 12))"
        if ($AllowedEmail) {
            foreach ($mail in $f[1], $f[2]) {
                if ($mail -notmatch $AllowedEmail) {
                    $h = New-Object RestrictedHit; $h.Path = $id; $h.Line = 0; $h.Family = 'commit-identity'; $h.Level = 'fail'; $hits.Add($h)
                }
            }
        }
        foreach ($kind in 'commit', 'content', 'binary') {
            foreach ($h in [RestrictedScanner]::Scan($id, $f[3], $rulesArray, $kind, $none, $tokens, $MaxHitsPerFile)) { $hits.Add($h) }
        }
    }
}

$failing = @($hits | Where-Object Level -eq 'fail')
$review = @($hits | Where-Object Level -eq 'review')
foreach ($h in $hits | Sort-Object Level, Path, Line) {
    $where = if ($h.Line -gt 0) { "$($h.Path):$($h.Line)" } else { $h.Path }
    $color = if ($h.Level -eq 'fail') { 'Red' } else { 'Yellow' }
    Write-Host ("{0,-6} {1}  [{2}]" -f $h.Level, $where, $h.Family) -ForegroundColor $color
}
$families = ($failing | Group-Object Family | Sort-Object Count -Descending | ForEach-Object { "$($_.Name) $($_.Count)" }) -join ', '
Write-Host ("check-restricted: {0}; {1} files; {2} rules ({3} private), {4} token hashes; {5} failing{6}, {7} for review" -f
    $mode, $scanned, $rules.Count, $private, $tokens.Count, $failing.Count, $(if ($families) { " ($families)" } else { '' }), $review.Count)
if ($private -eq 0 -and $tokens.Count -eq 0) {
    Write-Host 'check-restricted: the name families were NOT checked (no private patterns or token hashes supplied)' -ForegroundColor Yellow
}
if ($failing.Count -gt 0) { exit 1 }
exit 0
