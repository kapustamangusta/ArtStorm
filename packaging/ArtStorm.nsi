Unicode True
!include "LogicLib.nsh"
!include "x64.nsh"

Name "ArtStorm ${VERSION}"
OutFile "${INSTALLER}"
Icon "${APP_ICON}"
UninstallIcon "${APP_ICON}"
InstallDir "$LOCALAPPDATA\Programs\ArtStorm"
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show

Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Function .onInit
    ${IfNot} ${RunningX64}
        MessageBox MB_ICONSTOP "ArtStorm requires 64-bit Windows." /SD IDOK
        SetErrorLevel 1
        Abort
    ${EndIf}
FunctionEnd

Section "ArtStorm"
    SetShellVarContext current
    SetOutPath "$INSTDIR"
    File /oname=artstorm.exe "${BINARY}"
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    CreateShortCut "$SMPROGRAMS\ArtStorm.lnk" "$INSTDIR\artstorm.exe"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "DisplayName" "ArtStorm"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "DisplayIcon" "$INSTDIR\artstorm.exe"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "UninstallString" '$\"$INSTDIR\Uninstall.exe$\"'
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "NoModify" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "NoRepair" 1
SectionEnd

Section "Uninstall"
    SetShellVarContext current
    Delete "$SMPROGRAMS\ArtStorm.lnk"
    Delete "$INSTDIR\artstorm.exe"
    Delete "$INSTDIR\Uninstall.exe"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm"
    RMDir "$INSTDIR"
SectionEnd
