ALTER TABLE files
    ADD CONSTRAINT files_mime_type_length CHECK (length(mime_type) BETWEEN 1 AND 255);
