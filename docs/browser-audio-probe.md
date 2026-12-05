# Local Opus playback test

Select **Play test tone** to decode and play a quiet, generated 440 Hz tone.
The six raw mono Opus packets each cover 20 ms at 48 kHz. The page resumes
Web Audio during the click, checks decoded frame size, timestamps, samples
and volume, and waits for the output graph's completion event. Hiding the
page, starting a connection, or cancelling the test retires its decoder and
audio context. The test uses a three-second deadline. A pending context
close blocks another test until cleanup completes.

A pass measures local packet decoding and graph playback. Physical speaker
output requires listening. The separate **Play host audio when connecting**
option uses an admitted host's Opus stream. Browser connection ABI 9 supplies
the negotiated jitter target and exact 48 kHz source sample positions to its
Web Audio graph. The first packet starts after the jitter interval. Later
packets retain their source spacing, including silence across missing samples.
A callback that misses its device slot drops its sound. After 100 ms with
the device schedule empty, a fresh packet can establish a new startup lead.

Playback remains bounded to four charged packets and a 100 ms output horizon.
Each packet's capture deadline and observation permission must cover all of its
scheduled sound. Browser microphone forwarding and live phone latency testing
remain open under `fr-p3-browser-audio-ebf`. The packet representation follows
the [WebCodecs Opus registration](https://www.w3.org/TR/webcodecs-opus-codec-registration/).
