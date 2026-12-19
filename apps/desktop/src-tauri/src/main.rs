#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Manager, menu::{Menu,MenuItem}, tray::TrayIconBuilder, WindowEvent};
use std::{path::PathBuf,time::Duration};
use base64::{engine::general_purpose::STANDARD,Engine};

#[derive(Deserialize)] struct ConnectionConfig { listen:String,token:String }
#[derive(Serialize)] struct ApiError { status:u16,error:String }
fn fail(error:impl std::fmt::Display)->ApiError{ApiError{status:0,error:error.to_string()}}
fn config()->Result<ConnectionConfig,ApiError>{
    let path=std::env::var_os("BOOK_LIBRARY_CONFIG").map(PathBuf::from)
        .or_else(||std::env::var_os("ProgramData").map(|p|PathBuf::from(p).join("PersonalBookLibrary").join("config.json")))
        .ok_or_else(||fail("Set BOOK_LIBRARY_CONFIG"))?;
    let data=std::fs::read(path).map_err(fail)?;
    serde_json::from_slice(&data).map_err(fail)
}
#[tauri::command]
async fn api(method:String,path:String,body:Option<Value>)->Result<Value,ApiError>{
    if !path.starts_with("/api/v1/") || path.contains("..") || path.contains('\\') {return Err(fail("Invalid API path"));}
    let c=config()?;
    let addr:std::net::SocketAddr=c.listen.parse().map_err(fail)?;
    if !addr.ip().is_loopback(){return Err(fail("Only local service allowed"));}
    let method=reqwest::Method::from_bytes(method.as_bytes()).map_err(fail)?;
    if !matches!(method.as_str(),"GET"|"POST"|"PUT"){return Err(fail("Method not allowed"));}
    static CLIENT:std::sync::OnceLock<reqwest::Client>=std::sync::OnceLock::new();
    let client=if let Some(client)=CLIENT.get(){client.clone()}else{let client=reqwest::Client::builder().timeout(Duration::from_secs(300)).no_proxy().redirect(reqwest::redirect::Policy::none()).build().map_err(fail)?;let _=CLIENT.set(client.clone());client};
    let mut request=client.request(method,format!("http://{addr}{path}")).bearer_auth(c.token);
    if let Some(body)=body{request=request.json(&body);}
    let response=request.send().await.map_err(fail)?;
    let status=response.status();
    if !status.is_success(){
        let data:Value=response.json().await.unwrap_or(Value::Null);
        return Err(ApiError{status:status.as_u16(),error:data["error"].as_str().unwrap_or("Service request failed").into()});
    }
    if path.ends_with("/cover") || path.ends_with("/thumbnail") || path.contains("/illustrations/") || path.contains("/cover-candidate/"){
        let mime=response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v|v.to_str().ok()).unwrap_or("image/png").to_owned();
        let bytes=response.bytes().await.map_err(fail)?;
        return Ok(Value::String(format!("data:{mime};base64,{}",STANDARD.encode(bytes))));
    }
    response.json().await.map_err(fail)
}
#[tauri::command]
fn reader_fullscreen(window:tauri::Window,enabled:bool)->Result<(),ApiError>{window.set_fullscreen(enabled).map_err(fail)}
fn main(){
    let result=tauri::Builder::default()
      .plugin(tauri_plugin_dialog::init())
      .invoke_handler(tauri::generate_handler![api,reader_fullscreen])
      .setup(|app|{
          let show=MenuItem::with_id(app,"show","Открыть библиотеку",true,None::<&str>)?;
          let exit=MenuItem::with_id(app,"exit","Закрыть интерфейс",true,None::<&str>)?;
          let menu=Menu::with_items(app,&[&show,&exit])?;
          let mut builder=TrayIconBuilder::new().menu(&menu).tooltip("Личная библиотека");
          if let Some(icon)=app.default_window_icon(){builder=builder.icon(icon.clone());}
          builder.on_menu_event(|app,event|match event.id.as_ref(){
              "show"=>{if let Some(w)=app.get_webview_window("main"){let _=w.show();let _=w.set_focus();}},
              "exit"=>app.exit(0),
              _=>{}
          }).build(app)?;
          Ok(())
      })
      .on_window_event(|window,event|{if let WindowEvent::CloseRequested{api,..}=event{api.prevent_close();let _=window.hide();}})
      .run(tauri::generate_context!());
    if let Err(e)=result{eprintln!("{e}");}
}
