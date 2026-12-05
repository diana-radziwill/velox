# Regression test: load only the read-only helper, never run the installer.
$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $PSScriptRoot 'guest-tools.ps1'), [ref]$tokens, [ref]$errors)
if ($errors.Count -ne 0) { throw 'Installer parse failed' }
$helper = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Get-VeloxRunEntry'
}, $true)
if ($null -eq $helper) { throw 'Registry helper not found' }
. ([scriptblock]::Create($helper.Extent.Text))
# Simulate the registry provider on Linux, including an absent named value.
function Get-ItemProperty {
    [CmdletBinding()]
    param([string]$LiteralPath)
    return $script:mockProperties
}
$script:mockProperties = [pscustomobject]@{ OtherApplication = 'other.exe' }
if ($null -ne (Get-VeloxRunEntry 'mock' 'VeloxSessionAgent')) {
    throw 'Missing entry must return null'
}
$script:mockProperties = [pscustomobject]@{ VeloxSessionAgent = '"C:\Program Files\Velox Guest Tools\velox-session-agent.exe"' }
if ((Get-VeloxRunEntry 'mock' 'VeloxSessionAgent') -ne $script:mockProperties.VeloxSessionAgent) {
    throw 'Existing entry must be preserved'
}
$script:mockProperties = [pscustomobject]@{ VeloxSessionAgent = '' }
if ($null -eq (Get-VeloxRunEntry 'mock' 'VeloxSessionAgent')) {
    throw 'Existing empty entry must not be treated as missing'
}
Write-Host 'Installer registry lookup regression tests passed.'
