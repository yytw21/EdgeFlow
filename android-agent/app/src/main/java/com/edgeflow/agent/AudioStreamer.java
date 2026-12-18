package com.edgeflow.agent;

import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;

import java.io.DataOutputStream;
import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;

public final class AudioStreamer {
    public static final int SAMPLE_RATE = 48000;
    public static final int CHANNELS = 2;
    public static final int BITS_PER_SAMPLE = 16;
    public static final int FRAME_SAMPLES = 480; // 10ms @ 48kHz
    public static final int FRAME_BYTES = FRAME_SAMPLES * CHANNELS * (BITS_PER_SAMPLE / 8); // 1920 bytes

    private final int port;
    private volatile boolean running = true;
    private volatile boolean streamingEnabled = true;
    private volatile boolean audioAvailable = false;
    private volatile int activeSource = -1;

    private Thread serverThread;

    public AudioStreamer(int port) {
        this.port = port;
        this.audioAvailable = probeAudioCapture();
    }

    public boolean isAudioAvailable() {
        return audioAvailable;
    }

    public int getActiveSource() {
        return activeSource;
    }

    public void setStreamingEnabled(boolean enabled) {
        this.streamingEnabled = enabled;
    }

    private boolean probeAudioCapture() {
        int[] sources = new int[]{
                MediaRecorder.AudioSource.REMOTE_SUBMIX,
                MediaRecorder.AudioSource.MIC
        };
        int minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_16BIT
        );
        if (minBuf <= 0) minBuf = FRAME_BYTES * 4;

        for (int src : sources) {
            AudioRecord rec = null;
            try {
                rec = new AudioRecord(
                        src,
                        SAMPLE_RATE,
                        AudioFormat.CHANNEL_IN_STEREO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        Math.max(minBuf, FRAME_BYTES * 4)
                );
                if (rec.getState() == AudioRecord.STATE_INITIALIZED) {
                    activeSource = src;
                    System.out.println("[AudioStreamer] Probed audio source=" + src + " OK");
                    return true;
                }
            } catch (Throwable t) {
                System.err.println("[AudioStreamer] Probe source=" + src + " failed: " + t.getMessage());
            } finally {
                if (rec != null) {
                    try {
                        rec.release();
                    } catch (Throwable ignored) {
                    }
                }
            }
        }
        return false;
    }

    public void start() {
        serverThread = new Thread(this::serveLoop, "EdgeFlow-AudioServer");
        serverThread.setDaemon(true);
        serverThread.start();
    }

    public void stop() {
        running = false;
    }

    private void serveLoop() {
        // Loopback only: reachable via "adb forward", never from the LAN.
        try (ServerSocket server = new ServerSocket(port, 2, InetAddress.getLoopbackAddress())) {
            server.setReuseAddress(true);
            System.out.println("[AudioStreamer] Listening on port " + port);
            while (running) {
                try (Socket client = server.accept()) {
                    client.setTcpNoDelay(true);
                    client.setSendBufferSize(FRAME_BYTES * 8);
                    System.out.println("[AudioStreamer] Client connected: " + client.getRemoteSocketAddress());
                    streamToClient(client);
                } catch (IOException e) {
                    if (running) {
                        System.err.println("[AudioStreamer] Client ended: " + e.getMessage());
                    }
                }
            }
        } catch (IOException e) {
            System.err.println("[AudioStreamer] Server error: " + e.getMessage());
        }
    }

    private void streamToClient(Socket client) throws IOException {
        DataOutputStream out = new DataOutputStream(client.getOutputStream());
        out.writeInt(SAMPLE_RATE);
        out.writeShort(CHANNELS);
        out.writeShort(BITS_PER_SAMPLE);
        out.writeShort(FRAME_SAMPLES);
        out.flush();

        if (!audioAvailable || activeSource < 0) {
            // Keep connection open gently if audio capture is unavailable on this device
            try {
                while (running && !client.isClosed()) {
                    Thread.sleep(200);
                }
            } catch (InterruptedException ignored) {
            }
            return;
        }

        int minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_16BIT
        );
        int bufSize = Math.max(minBuf, FRAME_BYTES * 4);

        AudioRecord recorder = new AudioRecord(
                activeSource,
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_16BIT,
                bufSize
        );
        if (recorder.getState() != AudioRecord.STATE_INITIALIZED) {
            recorder.release();
            return;
        }

        byte[] frame = new byte[FRAME_BYTES];
        try {
            recorder.startRecording();
            while (running && !client.isClosed()) {
                if (!streamingEnabled) {
                    Thread.sleep(20);
                    continue;
                }
                int read = recorder.read(frame, 0, frame.length);
                if (read > 0) {
                    out.writeShort(read);
                    out.write(frame, 0, read);
                    out.flush();
                } else if (read < 0) {
                    break;
                }
            }
        } catch (InterruptedException ignored) {
        } finally {
            try {
                recorder.stop();
            } catch (Throwable ignored) {
            }
            recorder.release();
        }
    }
}
