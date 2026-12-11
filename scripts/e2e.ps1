# Plays the testdata wavs through the speakers into the live capture (the app or a standalone core
# must be up). For an automated check of the finals: scripts/e2e_check.py.
Start-Sleep 7
foreach ($f in 'mid_k8s', 'short_why', 'ru_question') {
  (New-Object Media.SoundPlayer "C:\dev\suflyor\core\testdata\$f.wav").PlaySync()
  Start-Sleep 2
}
