# Speech-recognition service. Audio is probed and decoded with PyAV (installed with faster-whisper, it carries its
# own ffmpeg libraries), so no system ffmpeg is needed: the image no longer holds Debian's ffmpeg tree (463 MB).
# Versions are pinned so a rebuild cannot change transcripts unnoticed.
FROM python:3.12-slim
RUN pip install --no-cache-dir faster-whisper==1.2.1 ctranslate2==4.8.5 av==19.0.2 onnxruntime==1.31.1 \
    numpy==2.5.4 tokenizers==0.23.3 huggingface_hub==2.4.0
ENV HF_HOME=/models
