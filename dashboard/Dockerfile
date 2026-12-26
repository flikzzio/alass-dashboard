FROM python:3.12-slim
# ffmpeg/ffprobe and ffsubsync: the dashboard's Resync runs Bazarr's alass-pp.sh hook, which needs both
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg && rm -rf /var/lib/apt/lists/* \
    && pip install --no-cache-dir ffsubsync webrtcvad-wheels
CMD ["python", "-I", "/app/server.py"]
