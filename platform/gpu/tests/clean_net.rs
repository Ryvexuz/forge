//! The net that cleans pictures says the same on the graphics card as on the processor.

use gpu::clean_net::CleanNet;
use gpu::{GpuContextOptions, shared_context_with};
use mediaio::clean_net::{Net, Seen};
use threads::Pool;

/// Numbers by chance, always the same ones, from 0 to 1.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 40) as f32 / (1_u64 << 24) as f32
    }
}

/// As many weights as the net wants, none of them learned.
fn net() -> Net {
    let mut chance = Chance(7);
    // Up to an eighth, above and below zero, as numbers of two bytes.
    let one = |_| {
        let sign = if chance.next() < 0.5 { 0x8000 } else { 0_u16 };
        let exponent = 8 + (chance.next() * 4.0) as u16;
        (sign | exponent << 10 | (chance.next() * 1024.0) as u16).to_le_bytes()
    };
    let bytes: Vec<u8> = (0..Net::count()).flat_map(one).collect();
    Net::read(&bytes).expect("as many as it wants")
}

#[test]
fn a_picture_is_cleaned_on_the_card_as_on_the_processor() {
    let options = GpuContextOptions {
        require_hardware: true,
        ..GpuContextOptions::default()
    };
    let context = match shared_context_with(options) {
        Ok(context) => context,
        Err(e) => {
            eprintln!("without a graphics card: {e}");
            return;
        }
    };
    let net = net();
    let card = CleanNet::new(context.clone(), &net).expect("the net on the card");
    let pool = Pool::shared();
    // Twice the same size and then another; none is a multiple of 32, and one is not even.
    for (wide, high, samples, twice) in [
        (200, 130, 4, true),
        (200, 130, 64, true),
        (97, 75, 1, false),
    ] {
        let mut chance = Chance(u64::from(samples));
        let mut three = |most: f32| -> Vec<[f32; 3]> {
            let one = |_| [(); 3].map(|()| chance.next() * most);
            (0..wide * high).map(one).collect()
        };
        let mut halves = [three(3.0), three(3.0)];
        // A lamp, and what is no number.
        halves[0][wide * 20 + 50] = [900.0, 700.0, 400.0];
        halves[1][wide * 40 + 60] = [f32::NAN, f32::INFINITY, -1.0];
        let (albedo, normal) = (three(1.0), three(1.0));
        let depth: Vec<f32> = three(5.0)
            .iter()
            .enumerate()
            .map(|(i, d)| if i < 9 * wide { 0.0 } else { d[0] + 0.1 })
            .collect();
        let seen = Seen {
            wide,
            halves: (&halves[0], twice.then_some(&halves[1])),
            albedo: &albedo,
            normal: &normal,
            depth: &depth,
            sharp: twice,
        };
        let processor = net.clean(&seen, samples, &pool).expect("on the processor");
        let on_card = card.clean(&seen, samples, &pool).expect("on the card");
        assert_eq!(processor.len(), on_card.len());
        let mut most = 0.0_f32;
        for (a, b) in processor.as_flattened().iter().zip(on_card.as_flattened()) {
            assert!(a.is_finite() && b.is_finite(), "{a} and {b}");
            most = most.max((a - b).abs() / (a.abs() + 0.01));
        }
        println!(
            "{wide} by {high}: {most:.5} apart at most on {}",
            context.adapter_info.name
        );
        assert!(most < 0.01, "{wide} by {high}: {most} apart");
    }
    if std::env::var_os("FORGE_FILM_TIME").is_some() {
        let (wide, high) = (1920, 1080);
        let one = vec![[0.5; 3]; wide * high];
        let depth = vec![1.0; wide * high];
        let seen = Seen {
            wide,
            halves: (&one, Some(&one)),
            albedo: &one,
            normal: &one,
            depth: &depth,
            sharp: true,
        };
        for _ in 0..6 {
            let begun = std::time::Instant::now();
            card.clean(&seen, 4, &pool).expect("on the card");
            println!(
                "1920 by 1080: {:.1} ms",
                begun.elapsed().as_secs_f64() * 1e3
            );
        }
    }
}
