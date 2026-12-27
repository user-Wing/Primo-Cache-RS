function Get-LabDisk($Image) {
    $current=Get-VHD -Path $Image.Path
    if (!$current.Attached -or $null -eq $current.DiskNumber) {throw 'Detached VHDX'}
    $d=Get-Disk -Number $current.DiskNumber
    $backing=Get-VHD -DiskNumber $d.Number
    if ($backing.Path -ne $Image.Path -or $d.Location -ne $Image.Path -or
        $Image.DiskIdentifier -ne $backing.DiskIdentifier -or $d.BusType -ne 'File Backed Virtual' -or
        $d.IsBoot -or $d.IsSystem -or $d.IsOffline -or $d.IsReadOnly -or $d.Size -ne 256MB) {
        throw 'Unexpected disk identity'
    }
    return $d
}

function New-LabVolume($Image) {
    $d=Get-LabDisk $Image
    if ($d.PartitionStyle -ne 'RAW') { throw 'Refusing non-empty disk' }
    $d | Initialize-Disk -PartitionStyle GPT
    $d=Get-LabDisk $Image
    if ($d.PartitionStyle -ne 'GPT') {throw 'Unexpected partition style'}
    $part=$d | New-Partition -UseMaximumSize -AssignDriveLetter
    $d=Get-LabDisk $Image
    if (!$part.Guid -or $part.DiskNumber -ne $d.Number -or !$part.DriveLetter -or
        (Get-Partition -DriveLetter $part.DriveLetter).Guid -ne $part.Guid) {throw 'Partition moved'}
    $null=$part | Format-Volume -FileSystem NTFS -NewFileSystemLabel 'PrimoLab' -Confirm:$false
    return $part
}

function Get-LabRoot($Image,$Part) {
    $d=Get-LabDisk $Image
    $p=@(Get-Partition -DiskNumber $d.Number | Where-Object Guid -EQ $Part.Guid)
    if ($p.Count -ne 1 -or !$p[0].DriveLetter) {throw 'Missing test partition'}
    $letter=$p[0].DriveLetter
    $vol=Get-Volume -DriveLetter $letter
    if ($vol.FileSystem -ne 'NTFS' -or $vol.FileSystemLabel -ne 'PrimoLab' -or
        $vol.Size -gt 256MB -or (Get-Partition -DriveLetter $letter).Guid -ne $Part.Guid) {
        throw 'Wrong lab volume'
    }
    return "${letter}:\"
}

function Remove-LabDisk($Image) {
    if (!$Image) {return}
    $final=Get-VHD -Path $Image.Path
    if ($final.DiskIdentifier -ne $Image.DiskIdentifier) {throw 'Image changed'}
    if ($final.Attached) {Dismount-VHD -Path $Image.Path}
    $final=Get-VHD -Path $Image.Path
    if ($final.Path -eq $Image.Path -and $final.DiskIdentifier -eq $Image.DiskIdentifier -and !$final.Attached) {
        Remove-Item -LiteralPath $Image.Path
        "Removed $($Image.Path)"
    } else {throw 'Lab image still attached or changed'}
}
