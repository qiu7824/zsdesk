<# Generate the public release page only from complete, hash-checked assets. #>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $Directory
)
$ErrorActionPreference='Stop'
$repo=Split-Path -Parent $PSScriptRoot
$feed=Get-Content -LiteralPath (Join-Path $Directory 'zsdesk-update.json') -Raw -Encoding utf8 | ConvertFrom-Json
$version=$feed.version
if($feed.format -ne 'zsdesk-update-v1' -or $version -notmatch '^\d+\.\d+\.\d+$'){throw 'Expected a stable ZSDesk manifest'}
$history=Get-Content -LiteralPath (Join-Path $repo 'CHANGELOG.md') -Raw -Encoding utf8
$latest=($history -split '(?m)^## ',3)[1].Trim()
if(!($latest.StartsWith("$version "))){throw 'Changelog version does not match the package'}
$prefix="https://github.com/qiu7824/zsdesk/releases/download/v$version"
$checked=@{}
function Get-DownloadLink([string]$Label,[string]$Edition,[string]$Suffix) {
    $name="ZSDesk-$version-$Edition-x64$Suffix"
    if(!$checked.ContainsKey($name)){
        $files=@($feed.files | Where-Object name -eq $name)
        $path=Join-Path $Directory $name
        if($files.Count -ne 1 -or (Get-Item -LiteralPath $path).Length -ne $files[0].size -or
            (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $files[0].sha256){throw "Missing or changed download $name"}
        $checked[$name]=$true
    }
    return "[$Label]($prefix/$name)"
}
$editions=[ordered]@{
    'full'=@('全量版','文件管理、网络访问和桌面格子，可自选组件')
    'standard'=@('标准版','多标签文件管理、搜索、预览和系统集成')
    'network'=@('网络版','标准版加 FTP、SFTP 和网络位置')
    'desktop'=@('桌面版','标准版加桌面格子和腾讯布局导入')
    'themed'=@('主题版','全量功能加云母、亚克力等窗口材质，配置独立')
    'desktop-box'=@('桌面盒子独立版','只用桌面格子，不含文件管理器、搜索和接管')
}
$notes=@(
    '## 下载哪一个？'
    ''
    '适用于 Windows 10 1809 及以上版本和 Windows 11，均为 x64。只需下载一个文件。'
    ''
)
if($feed.files.name -contains "ZSDesk-$version-full-x64-offline-setup.exe"){
    $notes+="- **第一次安装**，推荐 $(Get-DownloadLink '全量版离线安装包' 'full' '-offline-setup.exe')。使用 Windows Installer，文件名以 ``full-x64-offline-setup.exe`` 结尾。"
}
$notes+=@(
    "- **已安装旧版**，优先用「关于 ZSDesk → 检查更新」。手动升级请沿用原版型和安装方式。原来用 Inno 安装的全量版请下载 $(Get-DownloadLink '全量版常规安装包' 'full' '-setup.exe')。"
    "- **想免安装试用**，下载 $(Get-DownloadLink '全量版便携 ZIP' 'full' '.zip')，解压后运行 ``ZSDesk.exe``。升级前退出程序，保留 ``data``、``portable.flag`` 和 ``zsdesk-modules.ini``。"
    ''
    '| 版本 | 默认功能 | 常规安装 | 便携版 |'
    '| --- | --- | --- | --- |'
)
foreach($ed in $editions.Keys){
    $row=$editions[$ed]
    $notes+="| $($row[0]) ``$ed`` | $($row[1]) | $(Get-DownloadLink '安装包' $ed '-setup.exe') | $(Get-DownloadLink 'ZIP' $ed '.zip') |"
}
if($checked.Count -ne @($feed.files).Count){throw 'The download guide does not cover every release package'}
$mirror=(Get-Content -LiteralPath (Join-Path $repo 'packaging/lanzou-folder.txt') -Raw).Trim()
$notes+=@(
    ''
    "下方的 Source code 是开发源码。可用 [SHA-256 校验值]($prefix/SHA256SUMS.txt) 核对文件。[蓝奏云镜像]($mirror) 请认准版本号。"
    ''
    "## $latest"
)
$notes -join "`n"
