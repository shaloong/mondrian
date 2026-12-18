"""Exercise the Linux Media test binary against private PipeWire sinks only."""

import json
import os
from pathlib import Path
import signal
import struct
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack


def until(predicate, process):
    deadline = time.monotonic() + 4
    while not predicate():
        if process.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError(f"failed waiting for {process.args}")
        time.sleep(0.02)


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def fixed_maps(binary, lab):
    gate = "audio::linux_alsa_output::tests::named_alsa_output_uses_the_open_stream_speaker_order"
    for case, positions in [
        ("ordered", "FL,FR,FC,LFE,SL,SR"),
        ("permuted", "FR,FL,LFE,FC,SR,SL"),
        ("fixed-back", "FL,FR,RL,RR,FC,LFE"),
        ("duplicate", "FL,FR,FC,LFE,SR,SR"),
        ("missing", ""),
    ]:
        capture = lab / f"{case}.raw"
        config = lab / f"{case}.conf"
        chmap = f' chmap [ "{positions}" ]' if positions else ""
        config.write_text(f'pcm.lab {{ type null{chmap} }}\n'
                          f'pcm.!default {{ type file slave.pcm "lab" file "{capture}" format "raw" }}\n')
        env = dict(os.environ, ALSA_CONFIG_PATH=str(config), MONDRIAN_ALSA_CAPTURE=str(capture),
                   MONDRIAN_ALSA_SPEAKER_PROBE=case)
        subprocess.run([binary, "--ignored", "--exact", gate], env=env, check=True, timeout=10)


def check(binary, case, channels, lab, children):
    runtime = lab / "run"
    runtime.mkdir(mode=0o700)
    bus = runtime / "bus"
    env = dict(os.environ, GIO_USE_VFS="local", XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(lab),
               XDG_STATE_HOME=str(lab / "state"), PIPEWIRE_RUNTIME_DIR=str(runtime),
               PIPEWIRE_REMOTE="pipewire-0", DBUS_SESSION_BUS_ADDRESS=f"unix:path={bus}",
               ALSA_CONFIG_PATH=str(lab / "asound.conf"), MONDRIAN_ALSA_SPEAKER_PROBE=case,
               MONDRIAN_ALSA_CAPTURE=str(lab / "tap.raw"), MONDRIAN_ALSA_RESTART_DIR=str(lab))
    dropin = lab / "pipewire/pipewire.conf.d/90-test.conf"
    dropin.parent.mkdir(parents=True)
    restart = case == "restart"

    def start(*args):
        child = subprocess.Popen(args, env=env)
        children.callback(stop, child)
        return child

    def graph():
        dropin.write_text(f"""
context.objects = [
  {{ factory = adapter args = {{
    factory.name = support.null-audio-sink
    node.name = mondrian-test
    media.class = Audio/Sink
    audio.position = [ {channels} ]
    audio.channels = {len(channels.split())}
    monitor.channel-volumes = false
  }} }}
]
""")
        server = start("pipewire")
        until((runtime / "pipewire-0").exists, server)
        policy = start("wireplumber", "--profile=policy")
        return server, policy

    until(bus.exists, start("dbus-daemon", "--session", "--nofork", f"--address=unix:path={bus}"))
    server, policy = graph()
    pcm = '{ type pipewire server "pipewire-0" playback_node "mondrian-test" }'
    if restart:
        test = "lost_named_stream_retires_before_stereo_reopen"
    else:
        test = "named_alsa_output_uses_the_open_stream_speaker_order"
        pcm = f'{{ type file slave.pcm {pcm} file "{lab / "tap.raw"}" format "raw" }}'
    (lab / "asound.conf").write_text(f"pcm.!default {pcm}\n")

    def playback():
        return start(binary, "--ignored", "--exact", f"audio::linux_alsa_output::tests::{test}",
                     "--nocapture", "--test-threads=1")

    if restart:
        subject = playback()
        until((lab / "stream-active").exists, subject)
        stop(server)
        until((lab / "stream-retired").exists, subject)
        stop(policy)
        channels = "FL FR"
        graph()

    count = len(channels.split())
    capture = lab / "monitor.raw"
    monitor = start("pw-record", "--target=mondrian-test", "--raw", "--format=f32",
                    "--rate=48000", f"--channels={count}", "--channel-map=" + ",".join(channels.split()),
                    "--properties={ stream.capture.sink = true stream.dont-remix = true }", capture)

    def linked():
        objects = json.loads(subprocess.check_output(["pw-dump"], env=env, timeout=2))
        return sum(o["type"].endswith(":Link") and o["info"]["state"] == "active"
                   for o in objects) == count

    until(linked, monitor)
    if restart:
        (lab / "stereo-ready").touch()
    else:
        subject = playback()
    if subject.wait(timeout=10) != 0:
        raise RuntimeError(f"{case} playback failed")
    if monitor.poll() is not None:
        raise RuntimeError("sink monitor exited during playback")
    monitor.send_signal(signal.SIGINT)
    monitor.wait(timeout=3)
    with capture.open("rb") as stream:
        signals = [frame for frame in struct.iter_unpack(f"={count}f", stream.read()) if any(frame)]
    if restart:
        valid = bool(signals) and all(pair == (0.125, -0.125) for pair in signals)
    else:
        valid = signals == [tuple((index + 1) / 16 for index in range(count))]
    if not valid:
        raise RuntimeError(f"{case}: {len(signals)} nonzero frames, first {signals[:2]}")
    print(f"{case}: verified {len(signals)} nonzero frames", flush=True)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: verify-linux-audio-output.py <mondrian-media test binary>")
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp:
        fixed_maps(binary, Path(tmp))
    for case, channels in [
        ("pipewire-5.1-side", "FL FR FC LFE SL SR"),
        ("pipewire-5.1-back", "FL FR FC LFE RL RR"),
        ("pipewire-7.1", "FL FR FC LFE RL RR SL SR"),
        ("restart", "FL FR FC LFE SL SR"),
    ]:
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as children:
            check(binary, case, channels, Path(tmp), children)
