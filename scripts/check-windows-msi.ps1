param([Parameter(Mandatory)][string]$Path)

$ErrorActionPreference = 'Stop'
$config = Get-Content -LiteralPath "$PSScriptRoot/../src/tauri.conf.json" -Raw -Encoding utf8 | ConvertFrom-Json
$package = Get-Content -LiteralPath "$PSScriptRoot/../package.json" -Raw -Encoding utf8 | ConvertFrom-Json
$installer = New-Object -ComObject WindowsInstaller.Installer
$database = $installer.OpenDatabase((Resolve-Path -LiteralPath $Path).ProviderPath, 0)
$view = $database.OpenView('SELECT `Property`, `Value` FROM `Property`')
$view.Execute()
$properties = @{}
while ($row = $view.Fetch()) {
    $properties[$row.StringData(1)] = $row.StringData(2)
}
$view.Close()
if ($properties.Manufacturer -cne $config.bundle.publisher -or
    $properties.ProductVersion -cne $package.version -or
    $properties.ProductName -cne $config.productName -or
    $database.SummaryInformation(0).Property(7) -notlike 'x64;*') {
    throw 'MSI publisher, version, product name or architecture did not match the release.'
}
Write-Output "Verified MSI: $($properties.ProductName) $($properties.ProductVersion) x64 ($($properties.Manufacturer))"
