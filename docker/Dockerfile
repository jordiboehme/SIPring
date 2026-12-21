# Build stage: compiles dependencies that need a toolchain on armv7 (httptools, uvloop)
FROM python:3.13-slim AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    gcc \
    libc-dev \
    && rm -rf /var/lib/apt/lists/*

RUN python -m venv /opt/venv
ENV PATH="/opt/venv/bin:$PATH"

COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt

# Final stage: runtime only, no compiler toolchain
FROM python:3.13-slim

WORKDIR /app

COPY --from=builder /opt/venv /opt/venv
ENV PATH="/opt/venv/bin:$PATH"

# Copy application code
COPY sipring/ sipring/
COPY pyproject.toml .

# Create data directory
RUN mkdir -p /data

# Environment variables
ENV SIPRING_DATA_DIR=/data
ENV SIPRING_LOG_LEVEL=INFO

# Expose ports
# 8080: HTTP API (change it with SIPRING_PORT)
# 5062: SIP UDP (needs host networking or proper port mapping)
EXPOSE 8080
EXPOSE 5062/udp

# Health check
HEALTHCHECK --interval=30s --timeout=10s --start-period=5s --retries=3 \
    CMD python -c "import os, urllib.request; urllib.request.urlopen('http://localhost:' + os.environ.get('SIPRING_PORT', '8080') + '/health')"

# Run the application
CMD ["python", "-m", "sipring"]
