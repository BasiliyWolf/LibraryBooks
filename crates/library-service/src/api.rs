use crate::{books::{self, Metadata}, config::Config};
use anyhow::{anyhow, Context};
use axum::{body::Body, extract::{Path, Query, Request, State}, http::{header, StatusCode}, middleware::{self, Next}, response::{IntoResponse, Response}, routing::{get, post}, Json, Router};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, future::Future, path::{Path as FsPath, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;

#[derive(Clone)]
struct App(Arc<Config>, Arc<Imports>);
#[derive(Debug)]
struct ApiError(StatusCode, String);
type Result<T> = std::result::Result<T, ApiError>;
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self { Self(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()) }
}
impl From<rusqlite::Error> for ApiError { fn from(e: rusqlite::Error) -> Self { anyhow!(e).into() } }
impl From<std::io::Error> for ApiError { fn from(e: std::io::Error) -> Self { anyhow!(e).into() } }
impl From<serde_json::Error> for ApiError { fn from(e: serde_json::Error) -> Self { anyhow!(e).into() } }
impl IntoResponse for ApiError {
    fn into_response(self) -> Response { (self.0, Json(json!({"error":self.1}))).into_response() }
}
fn invalid(s: impl Into<String>) -> ApiError { ApiError(StatusCode::BAD_REQUEST,s.into()) }
fn missing() -> ApiError { ApiError(StatusCode::NOT_FOUND,"Book not found".into()) }

fn db(cfg: &Config) -> anyhow::Result<Connection> {
    let c = Connection::open(&cfg.database)?;
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    c.execute_batch("PRAGMA foreign_keys=ON;")?;
    Ok(c)
}
fn init(cfg: &Config) -> anyhow::Result<()> {
    db(cfg)?.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS books(id TEXT PRIMARY KEY, format TEXT NOT NULL, path TEXT NOT NULL,
        metadata TEXT NOT NULL, search TEXT NOT NULL, text TEXT NOT NULL, cover_type TEXT, cover BLOB, imported_at TEXT DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE IF NOT EXISTS progress(book_id TEXT PRIMARY KEY REFERENCES books(id), page INTEGER NOT NULL,
        revision INTEGER NOT NULL, updated_at TEXT DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS book_chapters(book_id TEXT PRIMARY KEY REFERENCES books(id), chapters TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS book_illustrations(book_id TEXT NOT NULL REFERENCES books(id), image_index INTEGER NOT NULL, byte_offset INTEGER NOT NULL, alt TEXT NOT NULL, mime TEXT NOT NULL, data BLOB NOT NULL, PRIMARY KEY(book_id,image_index));")?; Ok(())
}
async fn task<T: Send+'static, F: FnOnce(&Config,Connection)->Result<T>+Send+'static>(app: App, f:F)->Result<T> {
    tokio::task::spawn_blocking(move || { let c=db(&app.0)?; f(&app.0,c) }).await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR,e.to_string()))?
}
async fn auth(State(app):State<App>, req:Request, next:Next)->Response {
    let token = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|s|s.strip_prefix("Bearer ")).unwrap_or_default();
    if !bool::from(token.as_bytes().ct_eq(app.0.token.as_bytes())) {
        return (StatusCode::UNAUTHORIZED,Json(json!({"error":"Unauthorized"}))).into_response();
    }
    next.run(req).await
}
pub struct Server { listener:TcpListener, router:Router, app:App }
impl Server {
    pub async fn run(self, shutdown:impl Future<Output=()>+Send+'static)->anyhow::Result<()> {
        let worker = tokio::spawn(import_worker(self.app.clone()));
        let imports = self.app.1.clone();
        let stopping = imports.clone();
        let result = axum::serve(self.listener,self.router).with_graceful_shutdown(async move {
            shutdown.await;
            stopping.stop.store(true, Ordering::Release);
            stopping.wake.notify_one();
        }).await;
        imports.stop.store(true, Ordering::Release);
        imports.wake.notify_one();
        worker.await?;
        result?; Ok(())
    }
}
pub async fn prepare(path:PathBuf)->anyhow::Result<Server> {
    let cfg=Config::load(&path)?;
    init(&cfg)?;
    let listener=TcpListener::bind(cfg.listen).await?;
    let app=App(Arc::new(cfg), Arc::new(Imports::default()));
    let router=Router::new()
        .route("/api/v1/health",get(||async {Json(json!({"status":"ok","version":env!("CARGO_PKG_VERSION")}))}))
        .route("/api/v1/books",get(list))
        .route("/api/v1/import",post(import))
        .route("/api/v1/imports",get(list_imports).post(start_import))
        .route("/api/v1/imports/{id}",get(get_import))
        .route("/api/v1/imports/{id}/cancel",post(cancel_import))
        .route("/api/v1/settings",get(settings).put(save_settings))
        .route("/api/v1/books/{id}",get(detail).put(update))
        .route("/api/v1/books/{id}/cover",get(get_cover))
        .route("/api/v1/books/{id}/page",get(page))
        .route("/api/v1/books/{id}/chapters",get(chapters))
        .route("/api/v1/books/{id}/illustrations/{index}",get(illustration))
        .route("/api/v1/books/{id}/progress",get(progress).put(save_progress))
        .route_layer(middleware::from_fn_with_state(app.clone(),auth))
        .with_state(app.clone());
    Ok(Server{listener,router,app})
}
pub async fn serve(path:PathBuf,shutdown:impl Future<Output=()>+Send+'static)->anyhow::Result<()> { prepare(path).await?.run(shutdown).await }
fn root(cfg:&Config,c:&Connection)->Result<PathBuf> {
    let p:Option<String>=c.query_row("SELECT value FROM settings WHERE key='library'",[],|r|r.get(0)).optional()?;
    Ok(p.map(PathBuf::from).unwrap_or_else(||cfg.library.clone()))
}
async fn settings(State(app):State<App>)->Result<Json<Value>> {
    task(app,|cfg,c|Ok(Json(json!({"library":root(cfg,&c)?,"listen":cfg.listen,"ai_available":false,"online_covers_available":false})))).await
}
#[derive(Deserialize)] struct Settings { library:PathBuf }
async fn save_settings(State(app):State<App>,Json(s):Json<Settings>)->Result<Json<Value>> {
    let guard=app.1.gate.clone().try_lock_owned().map_err(|_|ApiError(StatusCode::CONFLICT,"Import in progress".into()))?;
    task(app,move |cfg,mut c|{
        let _guard=guard;
        if !s.library.is_absolute(){return Err(invalid("Use an absolute library path"));}
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n:i64=tx.query_row("SELECT count(*) FROM books",[],|r|r.get(0))?;
        if n>0 && root(cfg,&tx)?!=s.library {return Err(ApiError(StatusCode::CONFLICT,"Library already contains books; relocation is not supported yet".into()));}
        std::fs::create_dir_all(&s.library)?;
        tx.execute("INSERT INTO settings VALUES('library',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[s.library.to_string_lossy().as_ref()])?;
        tx.commit()?; Ok(Json(json!({"library":s.library})))
    }).await
}
#[derive(Serialize)] struct Book { id:String, format:String, metadata:Metadata, has_cover:bool, page:u64, revision:u64 }
fn row_book(r:&rusqlite::Row<'_>)->rusqlite::Result<Book>{
    let raw:String=r.get(2)?;
    let metadata=serde_json::from_str(&raw).map_err(|e|rusqlite::Error::FromSqlConversionFailure(2,rusqlite::types::Type::Text,Box::new(e)))?;
    Ok(Book{id:r.get(0)?,format:r.get(1)?,metadata,has_cover:r.get(3)?,page:r.get(4)?,revision:r.get(5)?})
}
const SELECT:&str="SELECT b.id,b.format,b.metadata,b.cover IS NOT NULL,COALESCE(p.page,0),COALESCE(p.revision,0) FROM books b LEFT JOIN progress p ON b.id=p.book_id";
#[derive(Deserialize)] struct Search { q:Option<String>,limit:Option<u32>,offset:Option<u32> }
async fn list(State(app):State<App>,Query(q):Query<Search>)->Result<Json<Vec<Book>>> {
    task(app,move |_,c|{
        let term=q.q.unwrap_or_default().to_lowercase();
        let sql=format!("{SELECT} WHERE instr(b.search,?1)>0 OR ?1='' ORDER BY b.imported_at DESC,b.id LIMIT ?2 OFFSET ?3");
        let mut st=c.prepare(&sql)?;
        let rows=st.query_map(params![term,q.limit.unwrap_or(100).clamp(1,200),q.offset.unwrap_or(0)],row_book)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Json(rows))
    }).await
}
async fn detail(State(app):State<App>,Path(id):Path<String>)->Result<Json<Book>> {
    task(app,move|_,c|Ok(Json(c.query_row(&format!("{SELECT} WHERE b.id=?1"),[id],row_book).optional()?.ok_or_else(missing)?))).await
}
fn search_index(m:&Metadata)->String {
    format!("{} {} {} {} {} {} {} {}",m.title,m.author,m.series,m.tags.join(" "),m.comments,m.description,m.genre,m.year).to_lowercase()
}
async fn update(State(app):State<App>,Path(id):Path<String>,Json(m):Json<Metadata>)->Result<Json<Value>> {
    if m.rating>5 || m.title.trim().is_empty(){return Err(invalid("Title required; rating must be 0–5"));}
    task(app,move|_,c|{
        let n=c.execute("UPDATE books SET metadata=?1,search=?2 WHERE id=?3",params![serde_json::to_string(&m)?,search_index(&m),id])?;
        if n==0{return Err(missing());} Ok(Json(json!({"ok":true})))
    }).await
}
#[derive(Deserialize)] struct Import { path:PathBuf }
#[derive(Clone,Default,Serialize)] struct Report { imported:u64,duplicates:u64,failed:u64,errors:Vec<String> }
impl Report {
    fn error(&mut self, p:&FsPath,e:impl std::fmt::Display){self.failed+=1;if self.errors.len()<100{self.errors.push(format!("{}: {e}",p.display()).chars().take(1024).collect());}}
}
fn add(c:&Connection,library:&FsPath,path:&FsPath,bytes:&[u8])->anyhow::Result<bool>{
    let id=hex::encode(Sha256::digest(bytes));
    if c.query_row("SELECT 1 FROM books WHERE id=?1",[&id],|r|r.get::<_,i64>(0)).optional()?.is_some(){return Ok(false);}
    let ext=books::extension(path);
    let mut parsed=books::parse(&ext,bytes)?;
    if parsed.meta.title.trim().is_empty(){parsed.meta.title=path.file_stem().and_then(|n|n.to_str()).unwrap_or("Untitled").into();}
    let target=library.join(format!("{id}.{ext}"));
    std::fs::create_dir_all(library)?;
    // create_new avoids overwriting existing files. A prior failed DB write may leave the same hash file.
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&target){
        Ok(mut file)=>{use std::io::Write; if let Err(e)=file.write_all(bytes){drop(file);let _=std::fs::remove_file(&target);return Err(e.into());}},
        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{
            let actual=books::read_bounded(&target,books::MAX_BOOK)?;
            anyhow::ensure!(Sha256::digest(&actual)==Sha256::digest(bytes),"Existing target hash mismatch");
        },
        Err(e)=>return Err(e.into()),
    }
    let (kind,cover)=match parsed.cover{Some((k,v))=>(Some(k),Some(v)),None=>(None,None)};
    let tx=c.unchecked_transaction()?;
    let n=tx.execute("INSERT OR IGNORE INTO books(id,format,path,metadata,search,text,cover_type,cover) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![id,ext,target.to_string_lossy(),serde_json::to_string(&parsed.meta)?,search_index(&parsed.meta),parsed.text,kind,cover])?;
    if n>0 {
        tx.execute("INSERT INTO book_chapters(book_id,chapters) VALUES(?1,?2)",params![id,serde_json::to_string(&parsed.chapters)?])?;
        for (index,image) in parsed.illustrations.iter().enumerate(){tx.execute("INSERT INTO book_illustrations(book_id,image_index,byte_offset,alt,mime,data) VALUES (?1,?2,?3,?4,?5,?6)",params![id,index as u64,image.offset as u64,image.alt,image.mime,image.bytes])?;}
    }
    tx.commit()?;
    Ok(n>0)
}
fn import_file(c:&Connection,lib:&FsPath,p:&FsPath,r:&mut Report,imports:&Imports,id:Option<&str>){
    let mut do_add=|name:&FsPath,data:&[u8]|{if imports.cancelled(id){return;}match add(c,lib,name,data){Ok(true)=>r.imported+=1,Ok(false)=>r.duplicates+=1,Err(e)=>r.error(name,e)};if let Some(id)=id{let _=imports.change(id,|j|j.report=r.clone());}};
    match books::extension(p).as_str(){
        "fb2"|"epub"=>match books::read_bounded(p,books::MAX_BOOK){Ok(data)=>do_add(p,&data),Err(e)=>r.error(p,e)},
        "zip"=>{if let Err(e)=books::archive_files(p,||!imports.cancelled(id),&mut do_add){r.error(p,e);}},
        _=>{}
    }
}
const MAX_ACTIVE_IMPORTS: usize = 8;
const MAX_IMPORT_HISTORY: usize = 32;
#[derive(Clone,Serialize)]
struct ImportJob {
    id: String, path: PathBuf, status: &'static str, processed_files: u64,
    current_file: Option<PathBuf>, cancel_requested: bool, error: Option<String>,
    #[serde(flatten)] report: Report,
}
impl ImportJob {
    fn active(&self)->bool { matches!(self.status,"queued"|"running") }
}
#[derive(Default)]
struct Imports {
    jobs: Mutex<VecDeque<ImportJob>>,
    gate: Arc<tokio::sync::Mutex<()>>,
    wake: tokio::sync::Notify,
    stop: AtomicBool,
    sequence: AtomicU64,
}
impl Imports {
    fn jobs(&self)->Result<std::sync::MutexGuard<'_,VecDeque<ImportJob>>> {
        self.jobs.lock().map_err(|_|ApiError(StatusCode::INTERNAL_SERVER_ERROR,"Import state unavailable".into()))
    }
    fn change(&self,id:&str,change:impl FnOnce(&mut ImportJob))->Result<ImportJob> {
        let mut jobs=self.jobs()?;
        let job=jobs.iter_mut().find(|j|j.id==id).ok_or_else(||ApiError(StatusCode::NOT_FOUND,"Import job not found".into()))?;
        change(job); Ok(job.clone())
    }
    fn cancelled(&self,id:Option<&str>)->bool {
        self.stop.load(Ordering::Acquire) || id.is_some_and(|id|self.jobs().map(|jobs|jobs.iter().find(|j|j.id==id).map_or(true,|j|j.cancel_requested)).unwrap_or(true))
    }
}
fn validate_source(path:&FsPath)->Result<()> {
    if !path.is_absolute() || !path.exists() || !(path.is_dir() || path.is_file()) { return Err(invalid("Source must be an existing absolute path")); }
    if path.is_file() && !matches!(books::extension(path).as_str(),"fb2"|"epub"|"zip") { return Err(invalid("Unsupported source format")); }
    Ok(())
}
fn run_import(cfg:&Config,c:&Connection,path:&FsPath,imports:&Imports,id:Option<&str>)->Result<Report> {
    validate_source(path)?;
    let library=root(cfg,c)?;
    let canonical=library.canonicalize().context("Cannot access library folder")?;
    if path.canonicalize()?.starts_with(&canonical){return Err(invalid("Source cannot be inside library"));}
    let mut report=Report::default();
    let mut processed=0;
    let mut process=|p:&FsPath,report:&mut Report|->Result<()> {
        if !matches!(books::extension(p).as_str(),"fb2"|"epub"|"zip") {return Ok(());}
        if let Some(id)=id { imports.change(id,|j|j.current_file=Some(p.to_owned()))?; }
        import_file(c,&library,p,report,imports,id);
        processed+=1;
        if let Some(id)=id { imports.change(id,|j|{j.processed_files=processed;j.report=report.clone();})?; }
        Ok(())
    };
    if path.is_file(){if !imports.cancelled(id){process(path,&mut report)?;}}
    else{
        for entry in walkdir::WalkDir::new(path).follow_links(false).into_iter().filter_entry(|e|!e.path().canonicalize().map(|p|p.starts_with(&canonical)).unwrap_or(false)){
            if imports.cancelled(id){break;}
            match entry{Ok(e) if e.file_type().is_file()=>process(e.path(),&mut report)?,Err(e)=>report.error(path,e),_=>{}}
        }
    }
    Ok(report)
}
async fn import(State(app):State<App>,Json(i):Json<Import>)->Result<Json<Report>>{
    if !i.path.is_absolute(){return Err(invalid("Source must be an absolute path"));}
    let imports=app.1.clone();
    let guard=imports.gate.clone().lock_owned().await;
    task(app,move|cfg,c|{let _guard=guard; Ok(Json(run_import(cfg,&c,&i.path,&imports,None)?))}).await
}
async fn list_imports(State(app):State<App>)->Result<Json<Vec<ImportJob>>> {
    let jobs=app.1.jobs()?.iter().rev().cloned().collect();Ok(Json(jobs))
}
async fn get_import(State(app):State<App>,Path(id):Path<String>)->Result<Json<ImportJob>> {
    Ok(Json(app.1.change(&id,|_|{})?))
}
async fn cancel_import(State(app):State<App>,Path(id):Path<String>)->Result<Json<ImportJob>> {
    Ok(Json(app.1.change(&id,|j|{if j.active(){j.cancel_requested=true;if j.status=="queued"{j.status="cancelled";}}})?))
}
async fn start_import(State(app):State<App>,Json(i):Json<Import>)->Result<(StatusCode,Json<ImportJob>)> {
    if !i.path.is_absolute(){return Err(invalid("Source must be an absolute path"));}
    let imports=&app.1;
    let mut jobs=imports.jobs()?;
    if imports.stop.load(Ordering::Acquire) || jobs.iter().filter(|j|j.active()).count()>=MAX_ACTIVE_IMPORTS {
        return Err(ApiError(StatusCode::CONFLICT,"Import queue is full or stopping".into()));
    }
    while jobs.len()>=MAX_IMPORT_HISTORY { if let Some(pos)=jobs.iter().position(|j|!j.active()){jobs.remove(pos);}else{break;} }
    let id=format!("{}-{}",std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(),imports.sequence.fetch_add(1,Ordering::Relaxed));
    let job=ImportJob{id,path:i.path,status:"queued",processed_files:0,current_file:None,cancel_requested:false,error:None,report:Report::default()};
    jobs.push_back(job.clone());drop(jobs);imports.wake.notify_one();
    Ok((StatusCode::ACCEPTED,Json(job)))
}
async fn import_worker(app:App) {
    let imports=app.1.clone();
    loop {
        if imports.stop.load(Ordering::Acquire){break;}
        let next=match imports.jobs(){Ok(jobs)=>jobs.iter().find(|j|j.status=="queued").cloned(),Err(_)=>break};
        let Some(job)=next else {imports.wake.notified().await;continue;};
        let guard=imports.gate.clone().lock_owned().await;
        if imports.stop.load(Ordering::Acquire){break;}
        let Ok(job)=imports.change(&job.id,|j|{if j.status=="queued"{j.status="running";}}) else {continue;};
        if job.status!="running"{continue;}
        let worker_imports=imports.clone();let id=job.id.clone();
        let result=task(app.clone(),move|cfg,c|{let _guard=guard;run_import(cfg,&c,&job.path,&worker_imports,Some(&job.id))}).await;
        let cancelled=imports.cancelled(Some(&id));
        let _=imports.change(&id,|j|{j.current_file=None;match result{Ok(report)=>{j.report=report;j.status=if cancelled||j.cancel_requested{"cancelled"}else{"completed"};},Err(e)=>{j.status="failed";j.error=Some(e.1);}}});
    }
}
async fn get_cover(State(app):State<App>,Path(id):Path<String>)->Result<Response>{
    task(app,move|_,c|{
        let data:Option<(String,Vec<u8>)>=c.query_row("SELECT cover_type,cover FROM books WHERE id=?1 AND cover IS NOT NULL",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (kind,bytes)=data.ok_or_else(missing)?;
        Ok(([(header::CONTENT_TYPE,kind)],Body::from(bytes)).into_response())
    }).await
}
const PAGE_SIZE:usize=1400;
fn split_pages(text:&str)->Vec<&str>{
    let mut pages=Vec::new(); let mut start=0;let mut end=0;
    for word in text.split_inclusive(char::is_whitespace){
        if end>start && end-start+word.len()>PAGE_SIZE{pages.push(&text[start..end]);start=end;}
        end+=word.len();
    }
    pages.push(&text[start..end]);
    pages
}
async fn chapters(State(app):State<App>,Path(id):Path<String>)->Result<Json<Value>> {
    task(app,move|_,c|{
        let text:String=c.query_row("SELECT text FROM books WHERE id=?1",[&id],|r|r.get(0)).optional()?.ok_or_else(missing)?;
        let raw:Option<String>=c.query_row("SELECT chapters FROM book_chapters WHERE book_id=?1",[&id],|r|r.get(0)).optional()?;
        let indexed=raw.is_some();
        let mut entries:Vec<books::Chapter>=match raw{Some(s)=>serde_json::from_str(&s)?,None=>Vec::new()};
        if entries.first().map_or(true,|ch|ch.offset>0){entries.insert(0,books::Chapter{title:"Начало книги".into(),offset:0});}
        let pages=split_pages(&text);let mut offsets=Vec::with_capacity(pages.len());let mut offset=0;
        for p in &pages{offsets.push(offset);offset+=p.len();}
        let items:Vec<Value>=entries.iter().map(|ch|{let page=offsets.partition_point(|offset|*offset<=ch.offset).saturating_sub(1);let offset=text.get(offsets[page]..ch.offset).map(|s|s.encode_utf16().count()).unwrap_or(0);json!({"title":ch.title,"page":page,"offset":offset})}).collect();
        Ok(Json(json!({"indexed":indexed,"items":items})))
    }).await
}
#[derive(Deserialize)] struct PageQuery{index:Option<u64>}
async fn page(State(app):State<App>,Path(id):Path<String>,Query(q):Query<PageQuery>)->Result<Json<Value>>{
    task(app,move|_,c|{
        let text:String=c.query_row("SELECT text FROM books WHERE id=?1",[&id],|r|r.get(0)).optional()?.ok_or_else(missing)?;
        let pages=split_pages(&text);
        let index=usize::try_from(q.index.unwrap_or(0)).map_err(|_|invalid("Page out of range"))?;
        let p=pages.get(index).ok_or_else(||invalid("Page out of range"))?;
        let start:usize=pages[..index].iter().map(|p|p.len()).sum();let end=start+p.len();
        let mut stmt=c.prepare("SELECT image_index,byte_offset,alt FROM book_illustrations WHERE book_id=?1 AND byte_offset>=?2 AND (byte_offset<?3 OR (?4 AND byte_offset=?3)) ORDER BY byte_offset,image_index")?;
        let images=stmt.query_map(params![id,start as u64,end as u64,index+1==pages.len()],|row|Ok((row.get::<_,u64>(0)?,row.get::<_,u64>(1)?,row.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let illustrations:Vec<Value>=images.into_iter().filter_map(|(id,offset,alt)|p.get(..(offset as usize).checked_sub(start)?).map(|s|json!({"id":id,"offset":s.encode_utf16().count(),"alt":alt}))).collect();
        Ok(Json(json!({"index":index,"total":pages.len(),"text":p,"illustrations":illustrations})))
    }).await
}
async fn illustration(State(app):State<App>,Path((id,index)):Path<(String,u64)>)->Result<Response>{
    task(app,move|_,c|{
        let data:Option<(String,Vec<u8>)>=c.query_row("SELECT mime,data FROM book_illustrations WHERE book_id=?1 AND image_index=?2",params![id,index],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (mime,bytes)=data.ok_or_else(||ApiError(StatusCode::NOT_FOUND,"Illustration not found".into()))?;
        Ok(([(header::CONTENT_TYPE,mime)],Body::from(bytes)).into_response())
    }).await
}
#[derive(Serialize,Deserialize)] struct Progress{page:u64,revision:u64}
async fn progress(State(app):State<App>,Path(id):Path<String>)->Result<Json<Progress>>{
    task(app,move|_,c|{
        let exists=c.query_row("SELECT 1 FROM books WHERE id=?1",[&id],|r|r.get::<_,i64>(0)).optional()?.is_some();
        if !exists{return Err(missing());}
        Ok(Json(c.query_row("SELECT page,revision FROM progress WHERE book_id=?1",[id],|r|Ok(Progress{page:r.get(0)?,revision:r.get(1)?})).optional()?.unwrap_or(Progress{page:0,revision:0})))
    }).await
}
async fn save_progress(State(app):State<App>,Path(id):Path<String>,Json(p):Json<Progress>)->Result<Json<Progress>>{
    task(app,move|_,mut c|{
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let exists=tx.query_row("SELECT 1 FROM books WHERE id=?1",[&id],|r|r.get::<_,i64>(0)).optional()?.is_some();
        if !exists{return Err(missing());}
        let rev:u64=tx.query_row("SELECT revision FROM progress WHERE book_id=?1",[&id],|r|r.get(0)).optional()?.unwrap_or(0);
        if rev!=p.revision{return Err(ApiError(StatusCode::CONFLICT,"Progress changed on another client".into()));}
        let text:String=tx.query_row("SELECT text FROM books WHERE id=?1",[&id],|r|r.get(0))?;
        if p.page>=split_pages(&text).len() as u64{return Err(invalid("Invalid page"));}
        let next=rev+1;
        tx.execute("INSERT INTO progress(book_id,page,revision) VALUES(?1,?2,?3) ON CONFLICT(book_id) DO UPDATE SET page=excluded.page,revision=excluded.revision,updated_at=CURRENT_TIMESTAMP",params![id,p.page,next])?;
        tx.commit()?;Ok(Json(Progress{page:p.page,revision:next}))
    }).await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queue_cancellation_and_status() -> Result<()> {
        let imports=Imports::default();
        let job=ImportJob{id:"test".into(),path:PathBuf::from("test.fb2"),status:"queued",processed_files:0,current_file:None,cancel_requested:false,error:None,report:Report::default()};
        imports.jobs()?.push_back(job);
        assert!(!imports.cancelled(Some("test")));
        let job=imports.change("test",|j|{j.cancel_requested=true;j.status="cancelled";})?;
        assert!(!job.active());assert!(imports.cancelled(Some("test")));assert!(imports.cancelled(Some("unknown")));
        imports.stop.store(true,Ordering::Release);assert!(imports.cancelled(None));Ok(())
    }
    #[test]
    fn page_boundaries_match_legacy() {
        let text="Привет мир! Hello world.\n\n".repeat(250);
        let mut legacy=vec![String::new()];
        for word in text.split_inclusive(char::is_whitespace){if legacy.last().is_some_and(|p|p.len()+word.len()>PAGE_SIZE&&!p.is_empty()){legacy.push(String::new());}if let Some(p)=legacy.last_mut(){p.push_str(word);}}
        assert_eq!(split_pages(&text),legacy.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(split_pages(""),vec![""]);
    }
}
