# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Requires a valid, timestamped signature by the publisher whose certificate has this fingerprint.
param(
    [Parameter(Mandatory)][string]$Path,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-fA-F]{64}\z')][string]$PublisherSha256
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (!$IsWindows) { throw 'Checking a signature requires Windows.' }
$signature = Get-AuthenticodeSignature -LiteralPath $Path
if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or !$signature.TimeStamperCertificate -or
    $signature.SignerCertificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256) -ne $PublisherSha256) {
    throw "Missing, untrusted or untimed publisher signature on $(Split-Path -Leaf $Path)."
}
if ($signature.SignerCertificate.Subject -eq $signature.SignerCertificate.Issuer) {
    throw "A self-issued certificate signed $(Split-Path -Leaf $Path)."
}
