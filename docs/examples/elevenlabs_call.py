#!/usr/bin/env python3
"""Lets an ElevenLabs agent speak in a WhatsApp call made or received by Piuma.

    pip install websockets
    export PIUMA_KEY=...            # Piuma, Settings, AI and programs
    export ELEVENLABS_API_KEY=...   # elevenlabs.io, API keys
    export ELEVENLABS_AGENT_ID=...

    python3 elevenlabs_call.py wa-1 393331234567@s.whatsapp.net   # calls
    python3 elevenlabs_call.py                                    # waits for a call and answers it

In the agent's settings on ElevenLabs, choose PCM 16000 Hz for both the voice output and
the user input, and have its first message say that it's an AI and who it's calling for.
"""

import asyncio
import base64
import http.client
import json
import os
import sys
import urllib.parse
import urllib.request

import websockets

PIUMA = os.environ.get("PIUMA_URL", "http://127.0.0.1:48426")
ELEVENLABS = os.environ.get("ELEVENLABS_URL", "https://api.elevenlabs.io")
KEY = os.environ["PIUMA_KEY"]


def piuma(path, body=None):
    """One call to Piuma's API. `body` is an object, or raw audio."""
    data = body if body is None or isinstance(body, bytes) else json.dumps(body).encode()
    request = urllib.request.Request(PIUMA + path, data, {"Authorization": f"Bearer {KEY}"})
    try:
        with urllib.request.urlopen(request, timeout=60) as answer:
            return json.load(answer)
    except urllib.error.HTTPError as e:
        raise RuntimeError(json.load(e)["error"]) from None


def agent_address():
    query = urllib.parse.urlencode({"agent_id": os.environ["ELEVENLABS_AGENT_ID"]})
    address = f"{ELEVENLABS}/v1/convai/conversation/get-signed-url?{query}"
    request = urllib.request.Request(address, headers={"xi-api-key": os.environ["ELEVENLABS_API_KEY"]})
    with urllib.request.urlopen(request, timeout=20) as answer:
        return json.load(answer)["signed_url"]


async def talking():
    """Waits until somebody is on the line. False if the call ends first."""
    while (state := (await asyncio.to_thread(piuma, "/v1/calls"))["state"]) != "talking":
        if state == "none":
            return False
        await asyncio.sleep(0.2)
    return True


async def listen(agent):
    """The other person's voice, to the agent. Ends with the call."""
    host = urllib.parse.urlparse(PIUMA).netloc
    line = http.client.HTTPConnection(host, timeout=30)
    line.request("GET", "/v1/calls/audio", headers={"Authorization": f"Bearer {KEY}"})
    answer = await asyncio.to_thread(line.getresponse)
    while voice := await asyncio.to_thread(answer.read, 3200):  # a tenth of a second
        await agent.send(json.dumps({"user_audio_chunk": base64.b64encode(voice).decode()}))


async def speak(agent):
    """The agent's voice, to the other person."""
    async for message in agent:
        event = json.loads(message)
        kind = event.get("type")
        if kind == "conversation_initiation_metadata":
            formats = event["conversation_initiation_metadata_event"]
            for name in ("agent_output_audio_format", "user_input_audio_format"):
                if formats.get(name, "pcm_16000") != "pcm_16000":
                    raise RuntimeError(f"set {name} to PCM 16000 Hz in the agent's settings")
        elif kind == "audio":
            voice = base64.b64decode(event["audio_event"]["audio_base_64"])
            await asyncio.to_thread(piuma, "/v1/calls/audio", voice)
        elif kind == "interruption":
            await asyncio.to_thread(piuma, "/v1/calls/say", {"stop": True})
        elif kind == "ping":
            await agent.send(json.dumps({"type": "pong", "event_id": event["ping_event"]["event_id"]}))


async def main():
    if len(sys.argv) == 3:
        piuma("/v1/calls", {"account": sys.argv[1], "chat": sys.argv[2], "agent": True})
    else:
        print("Waiting for a call")
        while piuma("/v1/calls")["state"] != "incoming":
            await asyncio.sleep(1)
        piuma("/v1/calls/answer", {"agent": True})
    if not await talking():
        return print("No answer")
    async with websockets.connect(agent_address()) as agent:
        await agent.send(json.dumps({"type": "conversation_initiation_client_data"}))
        sides = [asyncio.create_task(listen(agent)), asyncio.create_task(speak(agent))]
        done, rest = await asyncio.wait(sides, return_when=asyncio.FIRST_COMPLETED)
        for side in rest:
            side.cancel()
    if piuma("/v1/calls")["state"] != "none":
        piuma("/v1/calls/end", {})  # finishes the sentence, then hangs up
    for side in done:
        side.result()
    print("Call over")


if __name__ == "__main__":
    asyncio.run(main())
