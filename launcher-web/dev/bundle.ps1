param([string]$Root, [string]$Out, [string]$StartPage = 'play')
# Bundles the launcher-web frontend + mock backend into ONE self-contained HTML file
# (import map of data: URL modules, inlined CSS and images). For showing the design only.
# Usage: powershell -File dev\bundle.ps1 -Root <launcher-web> -Out preview.html [-StartPage play]
$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path $Root).Path
function Rel([string]$full) { $full.Substring($Root.Length + 1).Replace('\', '/') }
function B64([string]$path) { [Convert]::ToBase64String([IO.File]::ReadAllBytes($path)) }

$assets = @{
  'background.jpg'   = 'data:image/jpeg;base64,' + (B64 "$Root\frontend\assets\background.jpg")
  'emblem.png' = 'data:image/png;base64,' + (B64 "$Root\frontend\assets\emblem.png")
}
function Fix-Assets([string]$s) {
  foreach ($k in $assets.Keys) { $s = [regex]::Replace($s, '(\.\./)?assets/' + [regex]::Escape($k), $assets[$k]) }
  $s
}

# --- CSS: base, shell, themes, pages (with @import inlined)
function Read-Css([string]$path) {
  $dir = Split-Path $path
  $css = [IO.File]::ReadAllText($path)
  $css = [regex]::Replace($css, '@import\s+url\(\s*["'']?([^"'')]+)["'']?\s*\)\s*;', {
    param($m) Read-Css (Join-Path $dir $m.Groups[1].Value)
  })
  $css
}
$css = (Read-Css "$Root\frontend\css\base.css") + "`n" + (Read-Css "$Root\frontend\css\shell.css") + "`n" + (Read-Css "$Root\frontend\css\themes.css") + "`n" + (Read-Css "$Root\frontend\pages\pages.css")
$css = Fix-Assets $css

# --- JS modules
$files = @(Get-ChildItem "$Root\frontend\js", "$Root\frontend\pages" -Filter *.js -File -Recurse) + @(Get-Item "$Root\dev\mock.js") + @(Get-ChildItem "$Root\dev\mock" -Filter *.js -File)
$imports = [ordered]@{}
foreach ($f in $files) {
  $dir = Split-Path $f.FullName
  $src = [IO.File]::ReadAllText($f.FullName)
  $src = [regex]::Replace($src, '(\bfrom\s*|\bimport\s*\(\s*|\bimport\s+)([''"])(\.{1,2}/[^''"]+)\2', {
    param($m)
    $target = [IO.Path]::GetFullPath((Join-Path $dir $m.Groups[3].Value))
    if (-not (Test-Path $target)) { Write-Warning "missing import $($m.Groups[3].Value) in $(Rel $f.FullName)" }
    $m.Groups[1].Value + $m.Groups[2].Value + '@rv/' + (Rel $target) + $m.Groups[2].Value
  })
  $src = Fix-Assets $src
  $imports['@rv/' + (Rel $f.FullName)] = 'data:text/javascript;base64,' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($src))
}
$map = @{ imports = $imports } | ConvertTo-Json -Compress -Depth 4

$html = @"
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Project ReVIve launcher (design preview)</title>
<style>
$css
.preview #titlebar { align-items: center; justify-content: flex-start; padding-left: 30px; gap: 12px; }
.preview #titlebar .wbtn { display: none; }
.preview #titlebar::before { content: 'INTERACTIVE DEMO'; font-size: 11px; font-weight: 700; letter-spacing: .12em; color: var(--text-primary); }
.preview #titlebar .drag::before { content: 'Simulated data. No game or cache files are changed.'; font-size: 12px; color: var(--text-secondary); }
</style>
<script type="importmap">$map</script>
<script>
try{localStorage.getItem('x')}catch(e){const m={};Object.defineProperty(window,'localStorage',{configurable:true,value:{getItem:k=>k in m?m[k]:null,setItem:(k,v)=>{m[k]=String(v)},removeItem:k=>{delete m[k]},clear:()=>{for(const k in m)delete m[k]}}})}
try{if(!location.hash)history.replaceState(null,'','#$StartPage')}catch(e){}
</script>
<script type="module">import '@rv/dev/mock.js'; import '@rv/frontend/js/main.js';</script>
</head>
<body></body>
</html>
"@
[IO.File]::WriteAllText($Out, $html, [Text.UTF8Encoding]::new($false))
"wrote $Out  $([int]((Get-Item $Out).Length/1KB)) KB, $($imports.Count) modules"
