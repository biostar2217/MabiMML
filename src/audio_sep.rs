//! 소리 나누기: Demucs v4 (htdemucs, Meta, MIT) → 드럼·베이스·나머지·보컬.
//!
//! 신경망 가운데만 ONNX(htdemucs_core.onnx)로 두고, 앞뒤의 STFT/iSTFT·조각 잇기는 여기서 한다.
//! 파이썬 demucs.api.Separator(shifts=0, overlap=0.25)와 같은 결과가 나오게 옮겼다.

use crate::progress::Progress;
use realfft::RealFftPlanner;
use std::sync::Arc;

pub const SR: u32 = 44100;
const SEG: usize = 343980; // 7.8초
const NFFT: usize = 4096;
const HL: usize = 1024;
const NBIN: usize = 2048; // 마지막 bin 은 버림
pub const SOURCES: [&str; 4] = ["drums", "bass", "other", "vocals"];
/// 6갈래 모델(htdemucs_6s)의 순서
pub const SOURCES6: [&str; 6] = ["drums", "bass", "other", "vocals", "guitar", "piano"];

fn hann() -> Vec<f64> {
    (0..NFFT).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / NFFT as f64).cos()).collect()
}

/// numpy 'reflect' 패딩 (가장자리 값은 되풀이하지 않음)
fn reflect_pad(x: &[f64], left: usize, right: usize) -> Vec<f64> {
    let n = x.len() as isize;
    let idx = |i: isize| -> usize {
        if n == 1 {
            return 0;
        }
        let period = 2 * (n - 1);
        let mut j = i.rem_euclid(period);
        if j >= n {
            j = period - j;
        }
        j as usize
    };
    (-(left as isize)..n + right as isize).map(|i| x[idx(i)]).collect()
}

struct Fft {
    win: Vec<f64>,
    fwd: Arc<dyn realfft::RealToComplex<f64>>,
    inv: Arc<dyn realfft::ComplexToReal<f64>>,
}

impl Fft {
    fn new() -> Fft {
        let mut p = RealFftPlanner::<f64>::new();
        Fft { win: hann(), fwd: p.plan_fft_forward(NFFT), inv: p.plan_fft_inverse(NFFT) }
    }

    /// torch.stft(center=True, reflect, normalized=True) → [프레임][2049] (re, im)
    fn stft(&self, x: &[f64]) -> Vec<Vec<(f64, f64)>> {
        let xp = reflect_pad(x, NFFT / 2, NFFT / 2);
        let n = 1 + (xp.len() - NFFT) / HL;
        let norm = 1.0 / (NFFT as f64).sqrt();
        let mut buf = self.fwd.make_input_vec();
        let mut spec = self.fwd.make_output_vec();
        (0..n)
            .map(|i| {
                for k in 0..NFFT {
                    buf[k] = xp[i * HL + k] * self.win[k];
                }
                self.fwd.process(&mut buf, &mut spec).unwrap();
                spec.iter().map(|c| (c.re * norm, c.im * norm)).collect()
            })
            .collect()
    }

    /// torch.istft(center=True, normalized=True, length)
    fn istft(&self, z: &[Vec<(f64, f64)>], length: usize) -> Vec<f64> {
        let n = z.len();
        let total = NFFT + HL * (n - 1);
        let mut y = vec![0f64; total];
        let mut w = vec![0f64; total];
        let mut spec = self.inv.make_input_vec();
        let mut buf = self.inv.make_output_vec();
        let scale = (NFFT as f64).sqrt() / NFFT as f64; // 정규화 되돌리기 + realfft 는 1/N 안 함
        for (i, fr) in z.iter().enumerate() {
            for (k, c) in spec.iter_mut().enumerate() {
                c.re = fr[k].0;
                c.im = fr[k].1;
            }
            spec[0].im = 0.0;
            spec[NFFT / 2].im = 0.0;
            self.inv.process(&mut spec, &mut buf).unwrap();
            for k in 0..NFFT {
                y[i * HL + k] += buf[k] * scale * self.win[k];
                w[i * HL + k] += self.win[k] * self.win[k];
            }
        }
        let p = NFFT / 2;
        (0..length)
            .map(|i| {
                let j = p + i;
                if j < total {
                    let ww = w[j];
                    y[j] / if ww > 1e-11 { ww } else { 1.0 }
                } else {
                    0.0
                }
            })
            .collect()
    }

    /// model._spec: 한 채널 SEG 길이 → [2048][le] 복소
    fn spec(&self, x: &[f64]) -> Vec<Vec<(f64, f64)>> {
        let le = SEG.div_ceil(HL);
        let pad = HL / 2 * 3;
        let xp = reflect_pad(x, pad, pad + le * HL - SEG);
        let z = self.stft(&xp); // [frames][2049]
        // 주파수 마지막 버리고, 프레임 2..2+le
        let mut out = vec![vec![(0.0, 0.0); le]; NBIN];
        for t in 0..le {
            for f in 0..NBIN {
                out[f][t] = z[t + 2][f];
            }
        }
        out
    }

    /// model._ispec: [2048][T] → SEG
    fn ispec(&self, z: &[Vec<(f64, f64)>]) -> Vec<f64> {
        let t_len = z[0].len();
        let pad = HL / 2 * 3;
        let le = HL * SEG.div_ceil(HL) + 2 * pad;
        // 주파수 하나(0) 붙이고 시간 앞뒤 2 프레임씩 0
        let frames: Vec<Vec<(f64, f64)>> = (0..t_len + 4)
            .map(|t| {
                (0..NBIN + 1)
                    .map(|f| if f < NBIN && t >= 2 && t < t_len + 2 { z[f][t - 2] } else { (0.0, 0.0) })
                    .collect()
            })
            .collect();
        let x = self.istft(&frames, le);
        x[pad..pad + SEG].to_vec()
    }
}

/// 한 조각 (2, SEG) → (소리 S개, 2, SEG)
fn run_segment(sess: &mut ort::session::Session, fft: &Fft, mix: &[Vec<f64>; 2]) -> Result<Vec<[Vec<f64>; 2]>, String> {
    use ort::value::Tensor;
    let z: Vec<Vec<Vec<(f64, f64)>>> = mix.iter().map(|c| fft.spec(c)).collect();
    let t_len = z[0][0].len();
    // mag: (1, 4, 2048, T)  채널 순서 [c0 re, c0 im, c1 re, c1 im]
    let mut mag = Vec::with_capacity(4 * NBIN * t_len);
    for c in 0..2 {
        for part in 0..2 {
            for f in 0..NBIN {
                for t in 0..t_len {
                    let v = z[c][f][t];
                    mag.push(if part == 0 { v.0 } else { v.1 } as f32);
                }
            }
        }
    }
    let mut mixv = Vec::with_capacity(2 * SEG);
    for c in mix {
        mixv.extend(c.iter().map(|v| *v as f32));
    }
    let tm = Tensor::from_array((vec![1i64, 2, SEG as i64], mixv.into_boxed_slice())).map_err(|e| e.to_string())?;
    let tg = Tensor::from_array((vec![1i64, 4, NBIN as i64, t_len as i64], mag.into_boxed_slice())).map_err(|e| e.to_string())?;
    let res = sess.run(ort::inputs!["mix" => tm, "mag" => tg]).map_err(|e| format!("소리 나누기 실패: {}", e))?;
    let (sshape, spec) = res.get("spec").ok_or("소리 나누기 모델 출력(spec)이 없습니다")?.try_extract_tensor::<f32>().map_err(|e| e.to_string())?; // (1,S,4,2048,T)
    let n_src = sshape[1] as usize;
    let (_, wave) = res.get("wave").ok_or("소리 나누기 모델 출력(wave)이 없습니다")?.try_extract_tensor::<f32>().map_err(|e| e.to_string())?; // (1,4,2,SEG)
    let mut out = Vec::new();
    for s in 0..n_src {
        let mut chans: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
        for c in 0..2 {
            let at = |part: usize, f: usize, t: usize| -> f64 { spec[(((s * 4 + c * 2 + part) * NBIN + f) * t_len) + t] as f64 };
            let zc: Vec<Vec<(f64, f64)>> = (0..NBIN).map(|f| (0..t_len).map(|t| (at(0, f, t), at(1, f, t))).collect()).collect();
            let xs = fft.ispec(&zc);
            let base = (s * 2 + c) * SEG;
            chans[c] = xs.iter().enumerate().map(|(i, v)| v + wave[base + i] as f64).collect();
        }
        out.push(chans);
    }
    Ok(out)
}

/// 44.1 kHz 스테레오 → 소리 S개 (SOURCES 또는 SOURCES6 순서), 각각 모노(L·R 평균).
/// 긴 곡도 메모리를 덜 쓰도록 결과는 바로 모노 f32 로 모은다 (채보는 모노만 씀)
pub fn separate(
    sess: &mut ort::session::Session,
    lr: [Vec<f32>; 2],
    prog: Option<&Arc<Progress>>,
) -> Result<Vec<Vec<f32>>, String> {
    if lr[0].is_empty() {
        return Err("소리가 비어 있습니다".into());
    }
    let len = lr[0].len();
    let fft = Fft::new();
    // 정규화 (모노 평균의 평균·표준편차, 표본 표준편차)
    let refm: Vec<f64> = (0..len).map(|i| (lr[0][i] as f64 + lr[1][i] as f64) * 0.5).collect();
    let mean = refm.iter().sum::<f64>() / len as f64;
    let var = refm.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / (len.max(2) - 1) as f64;
    let std = var.sqrt() + 1e-8;
    drop(refm);
    // 제자리에서 정규화 (복사본을 만들지 않음)
    let mut wav = lr;
    for ch in wav.iter_mut() {
        for v in ch.iter_mut() {
            *v = ((*v as f64 - mean) / std) as f32;
        }
    }
    let stride = (0.75 * SEG as f64) as usize;
    let weight: Vec<f64> = {
        let h = SEG / 2;
        let mut w: Vec<f64> = (1..=h).map(|v| v as f64).collect();
        w.extend((1..=SEG - h).rev().map(|v| v as f64));
        let m = w.iter().cloned().fold(0.0, f64::max);
        w.iter().map(|v| v / m).collect()
    };
    let mut out: Vec<Vec<f32>> = Vec::new();
    let mut sumw = vec![0f32; len];
    let offsets: Vec<usize> = (0..len).step_by(stride).collect();
    for (k, &off) in offsets.iter().enumerate() {
        if let Some(p) = prog {
            p.check().map_err(|_| "취소했습니다".to_string())?;
            p.set(Some(k as f64 / offsets.len() as f64), Some(&format!("소리 나누는 중 {}/{}", k + 1, offsets.len())));
        }
        let chunk_len = SEG.min(len - off);
        let delta = SEG - chunk_len;
        let start = off as isize - (delta / 2) as isize;
        let seg: [Vec<f64>; 2] = std::array::from_fn(|c| {
            (0..SEG as isize)
                .map(|i| {
                    let j = start + i;
                    if j >= 0 && (j as usize) < len { wav[c][j as usize] as f64 } else { 0.0 }
                })
                .collect()
        });
        let res = run_segment(sess, &fft, &seg)?;
        let trim = delta / 2;
        if out.is_empty() {
            out = vec![vec![0f32; len]; res.len()];
        }
        for s in 0..res.len() {
            for i in 0..chunk_len {
                out[s][off + i] += (weight[i] * 0.5 * (res[s][0][trim + i] + res[s][1][trim + i])) as f32;
            }
        }
        for i in 0..chunk_len {
            sumw[off + i] += weight[i] as f32;
        }
    }
    for st in out.iter_mut() {
        for (v, w) in st.iter_mut().zip(sumw.iter()) {
            *v = ((*v as f64 / *w as f64) * std + mean) as f32;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- SCNet (MIT, 4갈래)

/// SCNet(Tong 외 2024, 가중치 MIT — 저자 확인 starrytong/SCNet#35), audiojs 의 int8 ONNX (scnet.int8.onnx).
/// 신경망만 ONNX: 입력은 채널별 STFT(n 4096, hop 1024, 사각 창, 1/√n, 가운데 반사)의 실수·허수,
/// 11초(485100) 조각을 조각의 1/2 마다(겹침 2배; 1/4 보다 2배 빠르고 결과는 거의 같음 — 12-02 Ado 곡 Demucs 대비 일치 같음),
/// 조각마다 앞뒤 1/10 을 직선으로 줄였다 키움. Music-Source-Separation-Training 의 demix() 를 따름.
const SC_SEG: usize = 485100;
const SC_FR: usize = 476;
const SC_BIN: usize = 2049;

fn sc_stft(fwd: &Arc<dyn realfft::RealToComplex<f64>>, x: &[f64]) -> Vec<Vec<(f64, f64)>> {
    let xp = reflect_pad(x, NFFT / 2, NFFT / 2);
    let n = 1 + (xp.len() - NFFT) / HL;
    let norm = 1.0 / (NFFT as f64).sqrt();
    let mut buf = fwd.make_input_vec();
    let mut spec = fwd.make_output_vec();
    (0..n)
        .map(|i| {
            buf.copy_from_slice(&xp[i * HL..i * HL + NFFT]);
            fwd.process(&mut buf, &mut spec).unwrap();
            spec.iter().map(|c| (c.re * norm, c.im * norm)).collect()
        })
        .collect()
}

fn sc_istft(inv: &Arc<dyn realfft::ComplexToReal<f64>>, z: &[Vec<(f64, f64)>], length: usize) -> Vec<f64> {
    let n = z.len();
    let total = NFFT + HL * (n - 1);
    let mut y = vec![0f64; total];
    let mut w = vec![0f64; total];
    let mut spec = inv.make_input_vec();
    let mut buf = inv.make_output_vec();
    let scale = (NFFT as f64).sqrt() / NFFT as f64;
    for (i, fr) in z.iter().enumerate() {
        for (k, c) in spec.iter_mut().enumerate() {
            c.re = fr[k].0;
            c.im = fr[k].1;
        }
        spec[0].im = 0.0;
        spec[NFFT / 2].im = 0.0;
        inv.process(&mut spec, &mut buf).unwrap();
        for k in 0..NFFT {
            y[i * HL + k] += buf[k] * scale;
            w[i * HL + k] += 1.0;
        }
    }
    let p = NFFT / 2;
    (0..length).map(|i| if p + i < total { y[p + i] / w[p + i].max(1e-11) } else { 0.0 }).collect()
}

/// 44.1 kHz 스테레오 → [drums, bass, other, vocals] 모노
pub fn separate_scnet(sess: &mut ort::session::Session, lr: [Vec<f32>; 2], prog: Option<&Arc<Progress>>) -> Result<Vec<Vec<f32>>, String> {
    use ort::value::Tensor;
    let len = lr[0].len();
    if len == 0 {
        return Err("소리가 비어 있습니다".into());
    }
    let mut planner = RealFftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(NFFT);
    let inv = planner.plan_fft_inverse(NFFT);
    // 정규화: 모노 평균의 평균·표준편차(모집단)
    let mean = (0..len).map(|i| (lr[0][i] as f64 + lr[1][i] as f64) * 0.5).sum::<f64>() / len as f64;
    let var = (0..len).map(|i| ((lr[0][i] as f64 + lr[1][i] as f64) * 0.5 - mean).powi(2)).sum::<f64>() / len as f64;
    let std = var.sqrt() + 1e-8;
    let step = SC_SEG / 2;
    let border = SC_SEG - step;
    let padded = len > 2 * border;
    let norm: Vec<Vec<f64>> = lr.iter().map(|ch| ch.iter().map(|v| (*v as f64 - mean) / std).collect()).collect();
    drop(lr);
    let x: Vec<Vec<f64>> = if padded { norm.iter().map(|c| reflect_pad(c, border, border)).collect() } else { norm };
    let n = x[0].len();
    let fade = SC_SEG / 10;
    let mut win = vec![1f64; SC_SEG];
    for i in 0..fade {
        win[i] = i as f64 / (fade - 1) as f64;
        win[SC_SEG - 1 - i] = i as f64 / (fade - 1) as f64;
    }
    let mut out = vec![vec![0f32; n]; 4];
    let mut cnt = vec![0f32; n];
    let n_seg = if n <= SC_SEG { 1 } else { (n - SC_SEG).div_ceil(step) + 1 };
    let mut i = 0usize;
    let mut k = 0usize;
    loop {
        if let Some(p) = prog {
            p.check().map_err(|_| "취소했습니다".to_string())?;
            p.set(Some(k as f64 / n_seg as f64), Some(&format!("소리 나누는 중 {}/{}", k + 1, n_seg)));
        }
        let ln = SC_SEG.min(n - i);
        let reflect = ln > SC_SEG / 2 + 1;
        let seg: Vec<Vec<f64>> = x
            .iter()
            .map(|c| {
                let part = &c[i..i + ln];
                if ln == SC_SEG {
                    part.to_vec()
                } else if reflect {
                    let mut v = reflect_pad(part, 0, SC_SEG - ln);
                    v.truncate(SC_SEG);
                    v
                } else {
                    let mut v = part.to_vec();
                    v.resize(SC_SEG, 0.0);
                    v
                }
            })
            .collect();
        let z: Vec<Vec<Vec<(f64, f64)>>> = seg.iter().map(|c| sc_stft(&fwd, c)).collect();
        let nfr = z[0].len().min(SC_FR);
        let mut spec = vec![0f32; 4 * SC_BIN * SC_FR];
        for c in 0..2 {
            for t in 0..nfr {
                for f in 0..SC_BIN {
                    spec[((c * 2) * SC_BIN + f) * SC_FR + t] = z[c][t][f].0 as f32;
                    spec[((c * 2 + 1) * SC_BIN + f) * SC_FR + t] = z[c][t][f].1 as f32;
                }
            }
        }
        let tin = Tensor::from_array((vec![1i64, 4, SC_BIN as i64, SC_FR as i64], spec.into_boxed_slice())).map_err(|e| e.to_string())?;
        let res = sess.run(ort::inputs!["mix_spec" => tin]).map_err(|e| format!("소리 나누기 실패: {}", e))?;
        let (_, o) = res.get("stems_spec").ok_or("소리 나누기 모델 출력(stems_spec)이 없습니다")?.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        let mut w = win.clone();
        if i == 0 {
            w[..fade].iter_mut().for_each(|v| *v = 1.0);
        }
        let last = i + SC_SEG >= n;
        if last {
            w[SC_SEG - fade..].iter_mut().for_each(|v| *v = 1.0);
        }
        for s in 0..4 {
            let mut mono = vec![0f64; SC_SEG];
            for c in 0..2 {
                let at = |part: usize, f: usize, t: usize| -> f64 { o[((s * 4 + c * 2 + part) * SC_BIN + f) * SC_FR + t] as f64 };
                let zc: Vec<Vec<(f64, f64)>> = (0..nfr).map(|t| (0..SC_BIN).map(|f| (at(0, f, t), at(1, f, t))).collect()).collect();
                let y = sc_istft(&inv, &zc, SC_SEG);
                for j in 0..SC_SEG {
                    mono[j] += 0.5 * y[j];
                }
            }
            for j in 0..ln {
                out[s][i + j] += (mono[j] * w[j]) as f32;
            }
        }
        for j in 0..ln {
            cnt[i + j] += w[j] as f32;
        }
        if last {
            break;
        }
        i += step;
        k += 1;
    }
    let (a, b) = if padded { (border, border + len) } else { (0, len) };
    Ok(out
        .into_iter()
        .map(|st| (a..b).map(|j| ((st[j] as f64 / (cnt[j] as f64).max(1e-8)) * std) as f32).collect())
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflect_like_numpy() {
        // np.pad([1,2,3,4], (2,3), 'reflect') = [3,2,1,2,3,4,3,2,1]
        assert_eq!(reflect_pad(&[1.0, 2.0, 3.0, 4.0], 2, 3), vec![3.0, 2.0, 1.0, 2.0, 3.0, 4.0, 3.0, 2.0, 1.0]);
    }

    #[test]
    fn stft_istft_roundtrip() {
        let fft = Fft::new();
        // _spec 은 마지막 주파수 칸·가장자리 프레임을 버리므로, 부드러운 소리의 가운데만 비교
        let x: Vec<f64> = (0..SEG).map(|i| ((i as f64) * 0.01).sin() * 0.3 + ((i as f64) * 0.003).cos() * 0.2).collect();
        let z = fft.spec(&x);
        let y = fft.ispec(&z);
        let err = x[HL * 4..SEG - HL * 4].iter().zip(y[HL * 4..SEG - HL * 4].iter()).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(err < 1e-6, "err {}", err);
    }
}
