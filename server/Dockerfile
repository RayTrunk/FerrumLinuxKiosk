FROM python:3.13-slim
RUN apt-get update && apt-get install -y --no-install-recommends mosquitto && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 1000 --create-home flk && install -d -o flk -g flk -m 700 /data
WORKDIR /app
COPY api/requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY api/ .
USER flk
ENV PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
VOLUME /data
EXPOSE 8443 8883
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["python", "health.py"]
CMD ["python", "main.py"]
