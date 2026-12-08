-- B81a: the plugin that pushed a job into another plugin's shared queue.
-- NULL for a job its own plugin pushed. Written by the kernel from the calling
-- plugin's identity, never from the guest. Additive: the previous release
-- neither reads nor writes it.
ALTER TABLE plugin_queue ADD COLUMN sender TEXT;
