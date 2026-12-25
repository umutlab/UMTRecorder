//! H.264 + AAC in an MP4 file, written by Media Foundation.

use crate::auto::VideoPlan;
use crate::clock::SECOND;
use crate::gpu::{Gpu, missing};
use crate::mixer::{CHANNELS, RATE};
use std::path::Path;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, HSTRING, Interface, Result};

/// Pictures that may wait for the encoder. When all are in use the machine
/// is too slow and the frame is skipped.
const MAX_QUEUED: u32 = 12;
const AUDIO_BYTES_PER_SECOND: u32 = 24_000; // 192 kbit/s

/// Keeps Media Foundation running while it exists.
pub struct MediaFoundation(());

impl MediaFoundation {
    pub fn start() -> Result<Self> {
        // SAFETY: balanced by MFShutdown in Drop.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE)? };
        Ok(Self(()))
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: see `start`.
        let _ = unsafe { MFShutdown() };
    }
}

/// Whether the graphics card can encode H.264.
pub fn has_hardware_encoder() -> bool {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut list = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: on success `list` holds `count` interfaces in CoTaskMem memory;
    // each is released once and the array is freed once.
    unsafe {
        let found = MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        );
        if found.is_err() || list.is_null() {
            return false;
        }
        for i in 0..count as usize {
            drop(std::ptr::read(list.add(i)));
        }
        windows::Win32::System::Com::CoTaskMemFree(Some(list as _));
    }
    count > 0
}

pub struct Encoder {
    writer: IMFSinkWriter,
    pool: IMFVideoSampleAllocatorEx,
    video: u32,
    audio: Option<u32>,
}

/// An empty NV12 picture to draw into.
pub struct Picture {
    sample: IMFSample,
    pub texture: ID3D11Texture2D,
    pub slice: u32,
}

impl Encoder {
    /// Opens the file with a hardware or a software encoder, never the other kind.
    pub fn create(
        path: &Path,
        plan: &VideoPlan,
        gpu: &Gpu,
        hardware: bool,
        with_audio: bool,
    ) -> Result<Self> {
        // Not every encoder accepts the tuning parameters, so retry without them.
        Self::try_create(path, plan, gpu, hardware, true, with_audio)
            .or_else(|_| Self::try_create(path, plan, gpu, hardware, false, with_audio))
    }

    fn try_create(
        path: &Path,
        plan: &VideoPlan,
        gpu: &Gpu,
        hardware: bool,
        tuned: bool,
        with_audio: bool,
    ) -> Result<Self> {
        // SAFETY: COM calls on objects created here; every pointer is to a live local.
        unsafe {
            let options = attributes()?;
            options.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            options.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hardware.into())?;
            // Never block the capture loop; a full picture pool signals overload instead.
            options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            options.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &gpu.manager)?;
            let writer =
                MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &options)?;

            let encoded = video_type(&MFVideoFormat_H264, plan)?;
            encoded.SetUINT32(&MF_MT_AVG_BITRATE, plan.bitrate)?;
            encoded.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            let video = writer.AddStream(&encoded)?;

            let raw = video_type(&MFVideoFormat_NV12, plan)?;
            let tuning = if tuned {
                let t = attributes()?;
                t.SetUINT32(
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
                )?;
                t.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, plan.bitrate)?;
                // A key frame every two seconds keeps seeking fast.
                t.SetUINT32(&CODECAPI_AVEncMPVGOPSize, plan.fps * 2)?;
                Some(t)
            } else {
                None
            };
            writer.SetInputMediaType(video, &raw, tuning.as_ref())?;

            // Windows may quietly choose a software encoder, which could not keep
            // up with a plan made for the graphics card.
            if hardware && !uses_hardware(&writer, video) {
                return Err(MF_E_TOPO_CODEC_NOT_FOUND.into());
            }

            let audio = if with_audio {
                let index = writer.AddStream(&audio_type(&MFAudioFormat_AAC)?)?;
                writer.SetInputMediaType(index, &audio_type(&MFAudioFormat_PCM)?, None)?;
                Some(index)
            } else {
                None
            };

            let mut pool = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut pool)?;
            if pool.is_null() {
                return Err(missing());
            }
            let pool = IMFVideoSampleAllocatorEx::from_raw(pool);
            pool.SetDirectXManager(&gpu.manager)?;
            let mut bind = D3D11_BIND_RENDER_TARGET.0;
            if hardware {
                bind |= D3D11_BIND_VIDEO_ENCODER.0;
            }
            let texture = attributes()?;
            texture.SetUINT32(&MF_SA_D3D11_BINDFLAGS, bind as u32)?;
            pool.InitializeSampleAllocatorEx(3, MAX_QUEUED, &texture, &raw)?;

            writer.BeginWriting()?;
            Ok(Self { writer, pool, video, audio })
        }
    }

    /// A free picture, or `None` while the encoder is still busy with all of them.
    pub fn picture(&self) -> Result<Option<Picture>> {
        // SAFETY: COM calls; the sample always holds one DXGI buffer from our pool.
        unsafe {
            let sample = match self.pool.AllocateSample() {
                Ok(s) => s,
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => return Ok(None),
                Err(e) => return Err(e),
            };
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut texture = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut texture)?;
            if texture.is_null() {
                return Err(missing());
            }
            let texture = ID3D11Texture2D::from_raw(texture);
            Ok(Some(Picture { sample, texture, slice: buffer.GetSubresourceIndex()? }))
        }
    }

    pub fn write_video(&self, picture: Picture, time: i64, length: i64) -> Result<()> {
        // SAFETY: COM calls on live objects.
        unsafe {
            // A GPU buffer starts out "empty"; encoders check this length.
            let buffer = picture.sample.GetBufferByIndex(0)?;
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            picture.sample.SetSampleTime(time)?;
            picture.sample.SetSampleDuration(length)?;
            self.writer.WriteSample(self.video, &picture.sample)
        }
    }

    /// Writes interleaved samples starting at frame `position`.
    pub fn write_audio(&self, position: i64, samples: &[i16]) -> Result<()> {
        let Some(stream) = self.audio else { return Ok(()) };
        let mut position = position;
        for chunk in samples.chunks(RATE as usize * CHANNELS / 10) {
            let frames = (chunk.len() / CHANNELS) as i64;
            let bytes = size_of_val(chunk) as u32;
            // SAFETY: the buffer is at least `bytes` long and does not overlap `chunk`.
            unsafe {
                let buffer = MFCreateMemoryBuffer(bytes)?;
                let mut data = std::ptr::null_mut();
                buffer.Lock(&mut data, None, None)?;
                std::ptr::copy_nonoverlapping(chunk.as_ptr().cast(), data, bytes as usize);
                buffer.Unlock()?;
                buffer.SetCurrentLength(bytes)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime(position * SECOND / i64::from(RATE))?;
                sample.SetSampleDuration(frames * SECOND / i64::from(RATE))?;
                self.writer.WriteSample(stream, &sample)?;
            }
            position += frames;
        }
        Ok(())
    }

    /// Finishes the file. Without this an MP4 cannot be opened.
    pub fn finish(self) -> Result<()> {
        // SAFETY: consumes `self`, so nothing is written afterwards.
        unsafe { self.writer.Finalize() }
    }
}

/// Whether the encoder that was chosen for `stream` runs on the graphics card.
fn uses_hardware(writer: &IMFSinkWriter, stream: u32) -> bool {
    let Ok(writer) = writer.cast::<IMFSinkWriterEx>() else { return false };
    for index in 0.. {
        let (mut category, mut transform) = (GUID::zeroed(), None);
        // SAFETY: valid out pointers; the call fails after the last transform.
        let found = unsafe {
            writer.GetTransformForStream(stream, index, Some(&mut category), &mut transform)
        };
        let (Ok(()), Some(transform)) = (found, transform) else { return false };
        if category == MFT_CATEGORY_VIDEO_ENCODER {
            // SAFETY: plain queries. Every hardware encoder has this attribute.
            return unsafe {
                transform
                    .GetAttributes()
                    .is_ok_and(|a| a.GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute).is_ok())
            };
        }
    }
    false
}

fn attributes() -> Result<IMFAttributes> {
    let mut a = None;
    // SAFETY: valid out pointer.
    unsafe { MFCreateAttributes(&mut a, 4)? };
    a.ok_or_else(missing)
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

fn video_type(format: &GUID, plan: &VideoPlan) -> Result<IMFMediaType> {
    // SAFETY: COM calls on an object created here.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(plan.width, plan.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(plan.fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_CHROMA_SITING, MFVideoChromaSubsampling_MPEG2.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

fn audio_type(format: &GUID) -> Result<IMFMediaType> {
    let block = (CHANNELS * size_of::<i16>()) as u32;
    // SAFETY: COM calls on an object created here.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
        if *format == MFAudioFormat_PCM {
            t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * block)?;
        } else {
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_BYTES_PER_SECOND)?;
        }
        Ok(t)
    }
}
