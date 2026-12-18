Put the sounds here as wav, mp3, ogg or flac (checked in that order). Missing files are simply skipped.

| File name | Plays when |
|---|---|
| `newmessage` | direct or group message arrives |
| `newfile` | file offer arrives |
| `filedone` | file transfer completes |
| `nudge` | nudge sent or received |
| `ring_in` | incoming call (loops) |
| `ring_out` | outgoing call ringing (loops) |
| `mic_on`, `mic_off` | microphone toggled (silent without a microphone) |
| `speaker_on`, `speaker_off` | speaker toggled (silent without a speaker) |
| `cam_on`, `cam_off` | camera toggled; `cam_on` also starts a video call |
| `muted_talk` | you talk while muted |

A call start plays one sound: `cam_on` (video call), else `mic_on` (voice call), else `speaker_on`, else nothing.

Silent events: peer online, call ended, file failed. Busy status mutes everything.

Lookup order: `$LANCER_SOUNDS`, `<folder of the executable>/assets/sounds`, then this folder.
