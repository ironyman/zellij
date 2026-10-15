The traced build is ready. It has all the changes so far plus the render trace. To capture a trace, open a new terminal tab (PowerShell) and run:

$env:ZELLIJ_RENDER_TRACE = "$env:TEMP\zellij-render-trace.log"
Remove-Item $env:ZELLIJ_RENDER_TRACE -ErrorAction SilentlyContinue
& C:\Users\tests\source\repos\zellij\target\trace\debug\zellij.exe -s trace
