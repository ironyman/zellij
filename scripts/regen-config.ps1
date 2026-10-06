$cfg = "$env:APPDATA\Zellij\config\config.kdl"
Copy-Item $cfg "$cfg.bak-manual"                                   # back up your current config
& .\target\debug\zellij.exe setup --dump-config | Out-File -Encoding utf8 $cfg

# To try the defaults without touching your file,
zellij setup --clean