# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Signs and timestamps one unsigned program with the publisher's certificate, then checks the result.
# installer/build.ps1 calls it for every program and package in the protected signing job.
param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($env:SIGNING_CERT_SHA1 -notmatch '\A[0-9a-fA-F]{40}\z' -or $env:RELEASE_SIGNER_SHA256 -notmatch '\A[0-9a-fA-F]{64}\z') {
    throw 'The signing job has to name its certificate and the publisher pin.'
}
if ((Get-AuthenticodeSignature -LiteralPath $Path).Status -ne 'NotSigned') { throw "Expected an unsigned program at $Path." }
signtool.exe sign /sha1 $env:SIGNING_CERT_SHA1 /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $Path
if ($LASTEXITCODE -ne 0) { throw "Could not sign or timestamp $Path." }
signtool.exe verify /pa /tw $Path
if ($LASTEXITCODE -ne 0) { throw "Windows does not accept the signature on $Path." }
& (Join-Path $PSScriptRoot 'verify-signature.ps1') -Path $Path -PublisherSha256 $env:RELEASE_SIGNER_SHA256
