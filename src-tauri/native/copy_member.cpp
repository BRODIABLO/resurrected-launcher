// Compiled into the pinned StormLib target so no private struct layout crosses
// the Rust ABI. Only append to a fresh, unflushed launcher v1 archive.
#define __STORMLIB_SELF__
#include "StormLib.h"
#include "StormCommon.h"

// SAttrLoadAttributes skips high-offset v1 archives as "malformed". Read the
// launcher's exact v100 CRC32/FILETIME/MD5 layout without changing any flags.
extern "C" bool WINAPI LoadPackedAttributes(TMPQArchive *src)
{
    const DWORD count = src->pHeader->dwBlockTableSize;
    const ULONGLONG bytes = 8 + 28ULL * count;
    if (!count || count > src->dwFileTableSize || bytes > MAXDWORD)
        return false;
    HANDLE file;
    if (!SFileOpenFileEx(src, ATTRIBUTES_NAME, SFILE_OPEN_FROM_MPQ, &file))
        return false;
    BYTE *data = nullptr;
    if (SFileGetFileSize(file, nullptr) == bytes)
        data = STORM_ALLOC(BYTE, (DWORD)bytes);
    DWORD read = 0;
    bool valid = data && SFileReadFile(file, data, (DWORD)bytes, &read, nullptr) &&
                 read == bytes && !memcmp(data, "\x64\0\0\0\x07\0\0\0", 8);
    SFileCloseFile(file);
    if (valid) {
        for (DWORD i = 0; i < count; ++i) {
            TFileEntry &entry = src->pFileTable[i];
            memcpy(&entry.dwCrc32, data + 8 + 4*i, 4);
            memcpy(&entry.FileTime, data + 8 + 4*count + 8*i, 8);
            memcpy(entry.md5, data + 8 + 12*count + 16*i, 16);
        }
    }
    if (data)
        STORM_FREE(data);
    return valid;
}

// 1 = copied, 0 = unsupported representation (destination untouched),
// -1 = hard failure, discard the candidate. Never retry a partial write.
extern "C" int WINAPI CopyPackedMember(TMPQArchive *src, TMPQArchive *dst,
    const char *name, ULONGLONG size, void *buffer, DWORD capacity)
{
    const TFileEntry *in = GetFileEntryExact(src, name, 0);
    if (!in || in->dwFileSize != size || !capacity ||
        !(src->dwFlags & MPQ_FLAG_READ_ONLY) || (dst->dwFlags & MPQ_FLAG_READ_ONLY) ||
        dst->MpqPos || dst->pHeader->wFormatVersion != MPQ_FORMAT_VERSION_1 ||
        GetFileEntryExact(dst, name, 0))
        return -1;

    // Unencrypted sector offsets are relative to the member. No keys, patches,
    // single-unit files or unknown flags may take this path.
    if (src->MpqPos || src->pHeader->wFormatVersion != MPQ_FORMAT_VERSION_1 ||
        src->dwSectorSize != dst->dwSectorSize ||
        in->dwFlags != (MPQ_FILE_EXISTS | MPQ_FILE_COMPRESS) || !size)
        return 0;

    ULONGLONG from = in->ByteOffset, to;
    DWORD left = in->dwCmpSize;
    if (!left || from < MPQ_HEADER_SIZE_V1 ||
        from + left > src->pHeader->dwHashTablePos ||
        from + left > src->pHeader->dwBlockTablePos)
        return 0;
    if (!FileStream_GetSize(dst->pStream, &to) || to < MPQ_HEADER_SIZE_V1 ||
        to + left + dst->pHeader->dwHashTableSize * sizeof(TMPQHash) +
            dst->dwFileTableSize * sizeof(TMPQBlock) > MAXDWORD)
        return -1;

    // Allocate just the new name and table slot. The normal add path scans
    // the entire table for free space per file. Here we can append at EOF.
    DWORD index;
    TFileEntry *out = AllocateFileEntry(dst, name, 0, &index);
    if (!out)
        return -1;
    out->ByteOffset = to;
    while (left) {
        DWORD n = left < capacity ? left : capacity;
        if (!FileStream_Read(src->pStream, &from, buffer, n) ||
            !FileStream_Write(dst->pStream, &to, buffer, n))
            return -1;
        from += n;
        to += n;
        left -= n;
    }
    out->dwFileSize = in->dwFileSize;
    out->dwCmpSize = in->dwCmpSize;
    out->FileTime = in->FileTime;
    out->dwCrc32 = in->dwCrc32;
    memcpy(out->md5, in->md5, sizeof(out->md5));
    out->dwFlags = in->dwFlags;
    return 1;
}
