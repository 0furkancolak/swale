# take-picture.ps1 <file>: fails when Nafru Swale has no window, and saves a picture of the screen.
$ErrorActionPreference = 'Stop'
$window = Get-Process swale | Where-Object { $_.MainWindowHandle -ne 0 }
if (-not $window) { throw 'There is no window' }
Write-Output "The window is called '$($window.MainWindowTitle)'"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$picture = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
[System.Drawing.Graphics]::FromImage($picture).CopyFromScreen($screen.Location, [System.Drawing.Point]::Empty, $screen.Size)
$picture.Save((Join-Path (Get-Location) $args[0]))
