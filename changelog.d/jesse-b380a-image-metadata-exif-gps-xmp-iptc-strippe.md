Images no longer keep their metadata. A phone photo uploaded before this change
kept its GPS position, camera serial number and timestamps in the stored file,
and `/files/` served them to every visitor. `FileService::store`, the one path
that writes uploaded bytes, now removes the EXIF, GPS, XMP, IPTC, comment and
text metadata of every JPEG, PNG, GIF and WebP, at segment and chunk level and
without re-encoding a pixel; the color profile, the photo's rotation and a GIF's
looping are kept. This is a **behavior change**: stored image bytes and
`file_managed.filesize` differ from the upload's, and a malformed image is
refused with a 415. A new page, `/admin/config/media` ("Files and uploads"),
sets the policy (`file_metadata_policy`: strip, the default; uploader choice,
which acts as strip until the per upload checkbox arrives; keep) and whether a
kept image keeps its location (`file_metadata_keep_location`, off by default).
Image style derivatives never carry metadata and are now rotated upright by the
EXIF orientation, a **behavior change** for photos taken in portrait; see
`UPGRADING.md` for clearing derivatives cached earlier.
