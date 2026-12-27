# Независимые регрессионные проверки

Тесты используют только локальный HTTP-сервер и оригинальные синтетические MP4. Для полного набора Auto-quality создайте десять оригинальных немых файлов с помощью генератора. fixture-manifest.json фиксирует использованный ранее набор; байты новых файлов могут отличаться из-за версии FFmpeg.

```sh
python tests/independent/generate.py test-output/fixtures
python tests/independent/independent.py target/release/directvideo test-output/fixtures
python tests/independent/rc2_resume.py target/release/directvideo test-output/fixtures/04-1080-landscape-faststart.mp4
```

Нужен ffmpeg в PATH. Тесты проверяют совпадение байтов, полное декодирование, порядок запросов, отсутствие частичного файла при отказе, сильный ETag и отсутствие склейки разных версий источника.
