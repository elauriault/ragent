FROM python:3.14.11-slim-trixie
COPY requirements.txt /
RUN pip install --no-cache-dir -r /requirements.txt
# The container has one processor, but the maths libraries would start a thread for each one they see.
ENV OPENBLAS_NUM_THREADS=1
# Its home is the only place a program can write.
ENV HOME=/tmp
