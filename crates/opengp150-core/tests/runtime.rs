// SPDX-License-Identifier: GPL-3.0-only
use opengp150_core::{
    TunerState,
    dsp::{DspEngine, TUNER_DEC4_LEN},
    runtime::*,
};

#[test]
fn ignores_old_returns_and_fades_across_disconnects() {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(|| {
            let mut dsp = DspEngine::new();
            for slot in &mut dsp.slots {
                slot.enabled = false;
            }
            dsp.slots[0].enabled = true;
            dsp.slots[0].effect_id = 0xE40D_0001;
            let mut output = UsbLoopOutput::new();
            let wet = [[0.5; 64], [-0.25; 64]];
            let silence = [[0.; 64]; 2];
            let dry = [[0.125; 64]; 2];
            let mut run = |epoch, supported, open, returns: bool, bypass, expected: LoopStatus| {
                let mut send = [[9.; 64]; 2];
                let [mut l, mut r] = dry;
                dsp.global_bypass = bypass;
                output.process(
                    LoopStream {
                        epoch,
                        supported,
                        open,
                        returns: returns.then_some(&wet),
                        send: &mut send,
                    },
                    &mut l,
                    &mut r,
                    |l, r, insert| dsp.process_stereo_block_with_usb_loop(l, r, Some(insert)),
                );
                assert_eq!(output.status(), expected as u8);
                assert_eq!(send, if bypass || !supported { silence } else { dry });
                [l, r]
            };
            use LoopStatus::*;
            for _ in 0..8 {
                assert_eq!(run(0, true, true, true, false, Waiting), silence);
            }
            let fade_in = run(0, true, true, true, false, Live);
            assert_eq!((fade_in[0][0], fade_in[0][63]), (0.5 / 64., 0.5));
            assert_eq!(run(0, true, true, true, false, Live), wet);
            let fade_out = run(1, true, true, true, false, Interrupted);
            assert_eq!((fade_out[1][0], fade_out[1][63]), (-0.25 * 63. / 64., 0.));
            for _ in 0..8 {
                assert_eq!(run(1, true, true, true, false, Interrupted), silence);
            }
            run(1, true, true, true, false, Live);
            run(1, true, true, false, false, Interrupted);
            assert_eq!(run(1, true, false, true, false, Interrupted), silence);
            assert_eq!(run(1, false, true, true, false, Unsupported), silence);
            run(2, true, true, true, true, Off);
            assert_eq!(run(2, true, true, true, true, Off), dry);
            let mut tuner = TunerState::zeroed();
            tuner.a4_hz = 440;
            tuner.enabled = true;
            tuner.input_src = 1;
            let mut window = [0.; TUNER_DEC4_LEN];
            for block in 0..128 {
                let pcm = std::array::from_fn(|i| {
                    (std::f32::consts::TAU * 440. * (block * 64 + i) as f32
                        / dsp.sample_rate as f32)
                        .sin()
                        * 0.25
                });
                dsp.tuner_source(&tuner, &pcm);
            }
            let pitch = PitchWindow::capture(&dsp, &tuner, &mut window)
                .detect(&window)
                .unwrap();
            assert!((pitch.0 - 440.).abs() < 2.);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn tuner_holds_seven_misses_and_only_redraws_changes() {
    let mut tuner = TunerState::zeroed();
    let mut misses = 0;
    assert!(tuner.publish_pitch(&mut misses, Some((440., 9, 4, 0))));
    for _ in 0..7 {
        assert!(!tuner.publish_pitch(&mut misses, None));
    }
    assert_eq!(tuner.freq_hz, 440.);
    assert!(!tuner.publish_pitch(&mut misses, Some((440.05, 9, 4, 0))));
    assert_eq!(misses, 0);
    for _ in 0..7 {
        assert!(!tuner.publish_pitch(&mut misses, None));
    }
    assert!(tuner.publish_pitch(&mut misses, None));
    assert_eq!((tuner.note_idx, tuner.freq_hz), (255, 0.));
    assert!(!tuner.publish_pitch(&mut misses, None));
}

#[test]
fn recording_levels_and_reamp_without_a_host() {
    assert_eq!(
        [0, 40, 80, 100, 255].map(usb_rec_vol_to_gain),
        [0., 0.5, 1., 2., 2.]
    );
    let (mut l, mut r) = ([1.; 64], [-1.; 64]);
    reamp(&mut l, &mut r, None, true);
    assert_eq!((l[63], r[63]), (1., -1.));
    reamp(&mut l, &mut r, None, false);
    assert_eq!([l, r], [[0.; 64]; 2]);
    reamp(&mut l, &mut r, Some((&[0.1; 64], &[0.2; 64])), false);
    assert_eq!((l[63], r[63]), (0.1, 0.2));
}
