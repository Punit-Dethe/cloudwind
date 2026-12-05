package dev.cloudwind.app

import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import org.junit.Assert.assertEquals
import org.junit.Test

class ShelfClipTypeTest {
    @Test
    fun classifiesSyncedVideosByMimeOrDesktopExtension() {
        val file = ShelfItem(id = "i1", category = "c1", kind = ShelfSync.KIND_FILE)
        assertEquals(CLIP_VIDEO, file.copy(mime = " Video/MP4 ", name = "unnamed").clipType)
        assertEquals(CLIP_VIDEO, file.copy(mime = "application/octet-stream", name = "clip.M4V").clipType)
        assertEquals(CLIP_VIDEO, file.copy(kind = ShelfSync.KIND_IMAGE, mime = "video/mp4").clipType)
        assertEquals(ShelfSync.KIND_IMAGE, file.copy(mime = "image/jpeg", name = "image.mov").clipType)
        assertEquals(ShelfSync.KIND_FILE, file.copy(name = "notes.pdf").clipType)
        assertEquals(ShelfSync.KIND_LINK, file.copy(kind = ShelfSync.KIND_LINK, name = "clip.mp4").clipType)
    }
}
