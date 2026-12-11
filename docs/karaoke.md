# Karaoke

Karaoke takes the vocals out of a song right on your computer, using AI models
from [Ultimate Vocal Remover](https://github.com/Anjok07/ultimatevocalremovergui).
Nothing is uploaded. It is still marked experimental while it's being tuned.

Turn it on with the switch under the lyrics. The first time, Limusic asks
before downloading a model (Light, Balanced or Best, swappable later in
**Settings ▸ Playback ▸ Karaoke**) and the runtime that runs it. After that the
playing song and the next two are prepared in the background, and the vocals
drop out the moment a song is ready, right where you are in it. Prepared songs
are kept on disk up to a size you choose, so they play straight away next time.

Light and Balanced keep up with playback on a processor; Best is meant for a
graphics card. The **Processor** setting picks one: on Windows Auto uses the
graphics card through DirectML, on Linux it's an opt-in through Vulkan (Intel,
AMD and NVIDIA), and on Apple Silicon an opt-in through CoreML. Songs over 15
minutes keep their vocals, and karaoke is off while a proxy is set.

[Documentation index](README.md) · [Project README](../README.md)
