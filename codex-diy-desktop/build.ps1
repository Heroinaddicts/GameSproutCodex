param(
    [string]$OutputDirectory = (Join-Path $PSScriptRoot 'bin'),
    [string]$PreviousEntryOutput
)
$ErrorActionPreference = 'Stop'
$framework = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319'
$refs = Join-Path ${env:ProgramFiles(x86)} 'Reference Assemblies\Microsoft\Framework\.NETFramework\v4.8'
$names = 'System', 'System.Core', 'System.Xaml', 'System.Web.Extensions', 'System.Net.Http', 'System.Windows.Forms', 'System.Drawing', 'WindowsBase', 'PresentationCore', 'PresentationFramework'
$references = foreach ($name in $names) {
    $path = Join-Path $refs "$name.dll"
    if (!(Test-Path -LiteralPath $path)) { throw "Missing .NET Framework 4.8 reference assembly: $path" }
    "/reference:$path"
}
$null = New-Item -ItemType Directory -Force -Path $OutputDirectory
$output = Join-Path $OutputDirectory 'Qwen-Codex-DIY.exe'
$sources = @(Get-ChildItem -LiteralPath $PSScriptRoot -Filter '*.cs' -File | ForEach-Object FullName)
$layout = Join-Path $PSScriptRoot 'MainWindow.xaml'
& (Join-Path $framework 'csc.exe') /nologo /target:winexe /platform:anycpu /optimize+ /codepage:65001 /main:CodexDiyDesktop.Program "/out:$output" "/resource:$layout,CodexDiyDesktop.MainWindow.xaml" @references @sources
if ($LASTEXITCODE -ne 0) { throw "C# compilation failed ($LASTEXITCODE)." }
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'App.config') -Destination "$output.config" -Force
Write-Output $output
if ($PreviousEntryOutput) {
    $entry = Join-Path $PSScriptRoot 'compat\PreviousDesktopEntry.cs'
    & (Join-Path $framework 'csc.exe') /nologo /target:winexe /platform:anycpu /optimize+ /codepage:65001 "/out:$PreviousEntryOutput" "/reference:$refs\System.Windows.Forms.dll" $entry
    if ($LASTEXITCODE -ne 0) { throw 'Failed to build the previous desktop entry point.' }
}
