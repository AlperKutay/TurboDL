@echo off
set ELECTRON_RUN_AS_NODE=1
"%LOCALAPPDATA%\Programs\@turbodldesktop\TurboDL.exe" "%LOCALAPPDATA%\Programs\@turbodldesktop\resources\native-host\host.cjs" --launch-arg=--hidden %*
