use std::time::{Duration,Instant};
fn wait(p:&rf_player::Player, label:&str, predicate:impl Fn(rf_player::PlayerState)->bool)->anyhow::Result<f64>{
    let begin=Instant::now();
    while begin.elapsed()<Duration::from_secs(2){
        if predicate(p.state()){return Ok(begin.elapsed().as_secs_f64()*1000.);}
        std::thread::sleep(Duration::from_millis(1));
    }
    anyhow::bail!("timed out {label}: {:?}",p.state())
}
fn main()->anyhow::Result<()>{
    let path=std::env::args_os().nth(1).expect("isolated synthetic file");
    let event=std::env::var_os("HYPERMEDIA_TEST_AUDIO_EVENT_WAIT").is_some();
    let mut sink=if event{rf_player::wasapi_sink_event()?}else{rf_player::wasapi_sink()?};
    sink.set_volume(0.);
    if event{assert!(sink.ready_event().is_some());}
    let mut p=rf_player::Player::new(rf_player::open(std::path::Path::new(&path))?,sink);
    p.set_volume(0.);
    p.play();
    let started=wait(&p,"start",|s|s.position>0.05&&s.playing)?;
    std::thread::sleep(Duration::from_millis(300));
    let before=p.state().position;
    p.seek(3.);
    let sought=wait(&p,"seek",|s|s.position>=3.&&s.position<3.2)?;
    p.pause();
    let paused=wait(&p,"pause",|s|!s.playing)?;
    let pause_pos=p.state().position;
    std::thread::sleep(Duration::from_millis(150));
    assert!((p.state().position-pause_pos).abs()<0.05);
    p.play();
    let resumed=wait(&p,"resume",|s|s.playing&&s.position>pause_pos+0.03)?;
    println!("event={event} start_ms={started:.2} initial_pos={before:.3} seek_ms={sought:.2} pause_ms={paused:.2} resume_ms={resumed:.2} position={:.3}",p.state().position);
    Ok(())
}
