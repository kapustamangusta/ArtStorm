Unicode True
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"

Name "ArtStorm ${VERSION}"
OutFile "${INSTALLER}"
Icon "${APP_ICON}"
UninstallIcon "${APP_ICON}"
InstallDir "$LOCALAPPDATA\Programs\ArtStorm"
InstallDirRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\ArtStorm" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show

Var Updating

Page directory SelectDirectory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Function .onInit
    ${IfNot} ${RunningX64}
        MessageBox MB_ICONSTOP "ArtStorm requires 64-bit Windows." /SD IDOK
        SetErrorLevel 1
        Abort
    ${EndIf}

    ${GetParameters} $0
    ${GetOptions} $0 "/UPDATEPID=" $1
    ${IfNot} ${Errors}
        StrCpy $Updating 1
        ; SYNCHRONIZE access is sufficient to wait for the editor to exit.
        System::Call 'kernel32::OpenProcess(i 0x00100000, i 0, i r1) p .r2 ?e'
        Pop $3
        ${If} $2 P<> 0
            System::Call 'kernel32::WaitForSingleObject(p r2, i 30000) i .r3'
            System::Call 'kernel32::CloseHandle(p r2)'
        ${ElseIf} $3 == 87
            ; ERROR_INVALID_PARAMETER means the editor has already exited.
            StrCpy $3 0
        ${EndIf}
        ${If} $3 != 0
            MessageBox MB_ICONSTOP "Close ArtStorm before running the installer again." /SD IDOK
            SetErrorLevel 1
            Abort
        ${EndIf}
    ${EndIf}
FunctionEnd

Function SelectDirectory
    ${If} $Updating == 1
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
