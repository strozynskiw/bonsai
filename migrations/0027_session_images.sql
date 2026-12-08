-- User images are session-owned data, never workspace files or execution grants.
CREATE TABLE session_images (
    session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    image_id TEXT NOT NULL CHECK (length(image_id) = 64),
    name TEXT NOT NULL,
    mime_type TEXT NOT NULL CHECK (mime_type IN ('image/png', 'image/jpeg', 'image/webp')),
    byte_len INTEGER NOT NULL CHECK (byte_len > 0 AND byte_len <= 5242880),
    width INTEGER NOT NULL CHECK (width > 0 AND width <= 8000),
    height INTEGER NOT NULL CHECK (height > 0 AND height <= 8000),
    image_bytes BLOB NOT NULL CHECK (length(image_bytes) = byte_len),
    thumbnail_png BLOB NOT NULL CHECK (length(thumbnail_png) BETWEEN 1 AND 262144),
    CHECK (width * height <= 16777216),
    PRIMARY KEY (session_id, image_id)
);

-- Receipt identity and cold recovery include attachment metadata, not image bytes.
ALTER TABLE server_commands ADD COLUMN images_json TEXT NOT NULL DEFAULT '[]';
