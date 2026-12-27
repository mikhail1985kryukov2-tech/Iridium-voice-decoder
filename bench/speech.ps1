# Synthetic speech fixture for the local audio tests only. Never routes sound
# to a speaker and never reads a microphone, radio or user recording.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Speech
$tts = New-Object System.Speech.Synthesis.SpeechSynthesizer
try {
    $fmt = [System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(
      8000, [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,
      [System.Speech.AudioFormat.AudioChannel]::Mono)
    $tts.SetOutputToWaveFile((Join-Path $PWD 'speech-fixture.wav'), $fmt)
    $tts.Speak('This is a test of speech detection. One two three. Checking audio levels with background noise.')
} finally {
    $tts.Dispose()
}
