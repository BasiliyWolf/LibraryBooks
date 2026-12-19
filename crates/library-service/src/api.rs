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
struct App(Arc<Config>, Arc<Imports>, Arc<tokio::sync::Semaphore>);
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
    let c=db(cfg)?;
    c.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS books(id TEXT PRIMARY KEY, format TEXT NOT NULL, path TEXT NOT NULL,
        metadata TEXT NOT NULL, search TEXT NOT NULL, text TEXT NOT NULL, cover_type TEXT, cover BLOB, imported_at TEXT DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE IF NOT EXISTS progress(book_id TEXT PRIMARY KEY REFERENCES books(id), page INTEGER NOT NULL,
        revision INTEGER NOT NULL, updated_at TEXT DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS book_chapters(book_id TEXT PRIMARY KEY REFERENCES books(id), chapters TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS book_illustrations(book_id TEXT NOT NULL REFERENCES books(id), image_index INTEGER NOT NULL, byte_offset INTEGER NOT NULL, alt TEXT NOT NULL, mime TEXT NOT NULL, data BLOB NOT NULL, PRIMARY KEY(book_id,image_index));
        CREATE TABLE IF NOT EXISTS catalog(book_id TEXT PRIMARY KEY REFERENCES books(id), format TEXT NOT NULL, summary TEXT NOT NULL, search TEXT NOT NULL, title_key TEXT NOT NULL, initial TEXT NOT NULL, has_cover INTEGER NOT NULL, imported_at TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS catalog_title ON catalog(title_key,book_id);
        CREATE INDEX IF NOT EXISTS catalog_initial_title ON catalog(initial,title_key,book_id);
        CREATE INDEX IF NOT EXISTS catalog_recent ON catalog(imported_at DESC,book_id);
        CREATE TABLE IF NOT EXISTS reading_state(book_id TEXT PRIMARY KEY REFERENCES books(id), status TEXT NOT NULL, updated_at TEXT DEFAULT CURRENT_TIMESTAMP);
        CREATE INDEX IF NOT EXISTS reading_state_status ON reading_state(status,updated_at DESC);
        CREATE TABLE IF NOT EXISTS thumbnails(book_id TEXT PRIMARY KEY REFERENCES books(id), data BLOB);
        CREATE VIRTUAL TABLE IF NOT EXISTS catalog_fts USING fts5(book_id UNINDEXED, search, tokenize='trigram');")?;
    // Only catalog metadata is migrated, never the book text or saved page positions.
    let mut last=String::new();
    loop {
        let batch={let mut stmt=c.prepare("SELECT b.id,b.format,b.metadata,b.cover IS NOT NULL,b.imported_at FROM books b LEFT JOIN catalog k ON k.book_id=b.id WHERE b.id>?1 AND k.book_id IS NULL ORDER BY b.id LIMIT 128")?;
            let rows=stmt.query_map([&last],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?,r.get::<_,String>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;rows};
        if batch.is_empty(){break;}
        let tx=c.unchecked_transaction()?;
        for (id,format,raw,cover,imported) in batch {let m:Metadata=serde_json::from_str(&raw)?;write_catalog(&tx,&id,&format,&m,cover,&imported)?;last=id;}
        tx.commit()?;
    }
    c.execute("INSERT OR IGNORE INTO reading_state(book_id,status,updated_at) SELECT book_id,'reading',updated_at FROM progress WHERE revision>0",[])?;
    Ok(())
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
    let cfg=tokio::task::spawn_blocking(move || -> anyhow::Result<Config> { let cfg=Config::load(&path)?; init(&cfg)?; Ok(cfg) }).await??;
    let listener=TcpListener::bind(cfg.listen).await?;
    let app=App(Arc::new(cfg), Arc::new(Imports::default()),Arc::new(tokio::sync::Semaphore::new(1)));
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
        .route("/api/v1/books/{id}/thumbnail",get(thumbnail))
        .route("/api/v1/books/{id}/cover-search",post(cover_search))
        .route("/api/v1/books/{id}/cover-candidate/{cover_id}",get(cover_candidate))
        .route("/api/v1/books/{id}/cover-select",axum::routing::put(cover_select))
        .route("/api/v1/books/{id}/reading",axum::routing::put(set_reading))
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
    task(app,|cfg,c|Ok(Json(json!({"library":root(cfg,&c)?,"listen":cfg.listen,"ai_available":false,"online_covers_available":true})))).await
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
#[derive(Serialize)] struct Book { id:String, format:String, metadata:Metadata, has_cover:bool, page:u64, revision:u64, reading_status:String }
fn row_book(r:&rusqlite::Row<'_>)->rusqlite::Result<Book>{
    let raw:String=r.get(2)?;
    let metadata=serde_json::from_str(&raw).map_err(|e|rusqlite::Error::FromSqlConversionFailure(2,rusqlite::types::Type::Text,Box::new(e)))?;
    Ok(Book{id:r.get(0)?,format:r.get(1)?,metadata,has_cover:r.get(3)?,page:r.get(4)?,revision:r.get(5)?,reading_status:r.get(6)?})
}
const SELECT:&str="SELECT b.id,b.format,b.metadata,b.cover IS NOT NULL,COALESCE(p.page,0),COALESCE(p.revision,0),COALESCE(r.status,'unread') FROM books b LEFT JOIN progress p ON b.id=p.book_id LEFT JOIN reading_state r ON r.book_id=b.id";
#[derive(Deserialize)] struct Search { q:Option<String>,limit:Option<u32>,offset:Option<u32>,letter:Option<String>,sort:Option<String>,reading:Option<bool>,compact:Option<bool>,format:Option<String> }
async fn list(State(app):State<App>,Query(q):Query<Search>)->Result<Json<Vec<Book>>> {
    task(app,move |_,c|{
        let term=q.q.unwrap_or_default().to_lowercase();let fts=term.chars().count()>=3;
        let letter=q.letter.unwrap_or_default().to_uppercase();let format=q.format.unwrap_or_default().to_lowercase();if !matches!(format.as_str(),""|"fb2"|"epub"){return Err(invalid("Invalid book format"));}
        let field=if q.compact.unwrap_or(false){"k.summary"}else{"b.metadata"};
        let join=if q.compact.unwrap_or(false){""}else{" JOIN books b ON b.id=k.book_id"};
        let order=if q.reading.unwrap_or(false){"r.updated_at DESC,k.book_id"}else if q.sort.as_deref()==Some("title")||!letter.is_empty(){"k.title_key,k.book_id"}else{"k.imported_at DESC,k.book_id"};
        let reading=if q.reading.unwrap_or(false){" AND r.status='reading'"}else{""};
        let letter_filter=if letter.is_empty(){""}else{" AND k.initial=?4"};
        let term_filter=if term.is_empty(){"1=1"}else if fts{"k.rowid IN (SELECT rowid FROM catalog_fts WHERE catalog_fts MATCH ?1)"}else{"instr(k.search,?1)>0"};
        let term=if fts{format!("\"{}\"",term.replace('"',"\"\""))}else{term};
        let sql=format!("SELECT k.book_id,k.format,{field},k.has_cover,COALESCE(p.page,0),COALESCE(p.revision,0),COALESCE(r.status,'unread') FROM catalog k{join} LEFT JOIN progress p ON p.book_id=k.book_id LEFT JOIN reading_state r ON r.book_id=k.book_id WHERE {term_filter}{reading}{letter_filter} AND (?5='' OR k.format=?5) ORDER BY {order} LIMIT ?2 OFFSET ?3");
        let mut st=c.prepare(&sql)?;
        let limit=q.limit.unwrap_or(100).clamp(1,200);let offset=q.offset.unwrap_or(0);
        let rows=st.query_map(params![term,limit,offset,letter,format],row_book)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Json(rows))
    }).await
}
async fn detail(State(app):State<App>,Path(id):Path<String>)->Result<Json<Book>> {
    task(app,move|_,c|Ok(Json(c.query_row(&format!("{SELECT} WHERE b.id=?1"),[id],row_book).optional()?.ok_or_else(missing)?))).await
}
fn search_index(m:&Metadata)->String {
    format!("{} {} {} {} {} {} {} {}",m.title,m.author,m.series,m.tags.join(" "),m.comments,m.description,m.genre,m.year).to_lowercase()
}
fn catalog_keys(title:&str)->(String,String){
    let trimmed=title.trim_start_matches(|c:char|c.is_whitespace()||matches!(c,'«'|'»'|'"'|'\''|'“'|'”'|'—'|'-'));
    let initial=trimmed.chars().next().and_then(|c|c.to_uppercase().next()).filter(|c|matches!(*c,'А'..='Я'|'Ё'|'A'..='Z')).map(|c|c.to_string()).unwrap_or_else(||"#".into());
    (trimmed.to_lowercase().replace('ё',"е"),initial)
}
fn write_catalog(c:&Connection,id:&str,format:&str,m:&Metadata,cover:bool,imported:&str)->anyhow::Result<()> {
    let (key,initial)=catalog_keys(&m.title);
    let mut summary=m.clone();summary.description.clear();summary.comments.clear();
    let search=search_index(m);
    c.execute("INSERT INTO catalog(book_id,format,summary,search,title_key,initial,has_cover,imported_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(book_id) DO UPDATE SET format=excluded.format,summary=excluded.summary,search=excluded.search,title_key=excluded.title_key,initial=excluded.initial,has_cover=excluded.has_cover",params![id,format,serde_json::to_string(&summary)?,search,key,initial,cover,imported])?;
    let rowid:i64=c.query_row("SELECT rowid FROM catalog WHERE book_id=?1",[id],|r|r.get(0))?;
    c.execute("DELETE FROM catalog_fts WHERE rowid=?1",[rowid])?;
    c.execute("INSERT INTO catalog_fts(rowid,book_id,search) VALUES(?1,?2,?3)",params![rowid,id,search])?;
    Ok(())
}
async fn update(State(app):State<App>,Path(id):Path<String>,Json(m):Json<Metadata>)->Result<Json<Value>> {
    if m.rating>5 || m.title.trim().is_empty(){return Err(invalid("Title required; rating must be 0–5"));}
    task(app,move|_,c|{
        let tx=c.unchecked_transaction()?;
        let n=tx.execute("UPDATE books SET metadata=?1,search=?2 WHERE id=?3",params![serde_json::to_string(&m)?,search_index(&m),id])?;
        if n==0{return Err(missing());}
        let (format,cover,imported):(String,bool,String)=tx.query_row("SELECT format,has_cover,imported_at FROM catalog WHERE book_id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        write_catalog(&tx,&id,&format,&m,cover,&imported)?;tx.commit()?;Ok(Json(json!({"ok":true})))
    }).await
}
#[derive(Deserialize)] struct Import { path:PathBuf }
#[derive(Clone,Default,Serialize)] struct Report { imported:u64,duplicates:u64,failed:u64,errors:Vec<String>,recovered:u64,warnings:Vec<String> }
impl Report {
    fn error(&mut self, p:&FsPath,e:impl std::fmt::Display){self.failed+=1;if self.errors.len()<100{self.errors.push(format!("{}: {e}",p.display()).chars().take(1024).collect());}}
}
fn add(c:&Connection,library:&FsPath,path:&FsPath,ext:&str,bytes:&[u8])->anyhow::Result<(bool,bool)>{
    let id=hex::encode(Sha256::digest(bytes));
    if c.query_row("SELECT 1 FROM books WHERE id=?1",[&id],|r|r.get::<_,i64>(0)).optional()?.is_some(){return Ok((false,false));}
    let mut parsed=books::parse(ext,bytes)?;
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
        let imported:String=tx.query_row("SELECT imported_at FROM books WHERE id=?1",[&id],|r|r.get(0))?;
        write_catalog(&tx,&id,&ext,&parsed.meta,kind.is_some(),&imported)?;
        tx.execute("INSERT INTO book_chapters(book_id,chapters) VALUES(?1,?2)",params![id,serde_json::to_string(&parsed.chapters)?])?;
        for (index,image) in parsed.illustrations.iter().enumerate(){tx.execute("INSERT INTO book_illustrations(book_id,image_index,byte_offset,alt,mime,data) VALUES (?1,?2,?3,?4,?5,?6)",params![id,index as u64,image.offset as u64,image.alt,image.mime,image.bytes])?;}
    }
    tx.commit()?;
    Ok((n>0,parsed.recovered))
}
fn import_file(c:&Connection,lib:&FsPath,p:&FsPath,r:&mut Report,imports:&Imports,id:Option<&str>){
    let format=match books::detect_format(p){Ok(f)=>f,Err(e)=>{r.error(p,e);return;}};
    let mut do_add=|name:&FsPath,ext:&str,data:anyhow::Result<Vec<u8>>|{if imports.cancelled(id){return;}match data.and_then(|data|add(c,lib,name,ext,&data)){
        Ok((true,recovered))=>{r.imported+=1;if recovered{r.recovered+=1;if r.warnings.len()<100{r.warnings.push(format!("{}: FB2 structure recovered; check the extracted text, original preserved",name.display()).chars().take(1024).collect());}}},Ok((false,_))=>r.duplicates+=1,Err(e)=>r.error(name,e)};if let Some(id)=id{let _=imports.change(id,|j|j.report=r.clone());}};
    match format.as_str(){
        "fb2"|"epub"=>do_add(p,&format,books::read_bounded(p,books::MAX_BOOK)),
        "zip"=>{if let Err(e)=books::archive_files(p,||!imports.cancelled(id),|name,data|{let entry=p.join(name);do_add(&entry,&books::extension(name),data);}){r.error(p,e);}},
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
async fn thumbnail(State(app):State<App>,Path(id):Path<String>)->Result<Response>{
    let permit=app.2.clone().acquire_owned().await.map_err(|e|ApiError(StatusCode::SERVICE_UNAVAILABLE,e.to_string()))?;
    task(app,move|_,c|{
        let _permit=permit;
        let cached:Option<Option<Vec<u8>>>=c.query_row("SELECT data FROM thumbnails WHERE book_id=?1",[&id],|r|r.get(0)).optional()?;
        let data=match cached{Some(data)=>data,None=>{
            let original:Vec<u8>=c.query_row("SELECT cover FROM books WHERE id=?1 AND cover IS NOT NULL",[&id],|r|r.get(0)).optional()?.ok_or_else(missing)?;
            let data=books::thumbnail(&original).ok();
            c.execute("INSERT OR IGNORE INTO thumbnails(book_id,data) VALUES(?1,?2)",params![id,data])?;data
        }};
        let bytes=data.ok_or_else(missing)?;
        Ok(([(header::CONTENT_TYPE,"image/jpeg")],Body::from(bytes)).into_response())
    }).await
}
fn cover_client()->anyhow::Result<reqwest::Client>{
    Ok(reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).user_agent("LibraryBooks/0.3.0 (manual cover lookup)").redirect(reqwest::redirect::Policy::custom(|attempt|{if attempt.previous().len()>=3||attempt.url().scheme()!="https"||!matches!(attempt.url().host_str(),Some("openlibrary.org"|"covers.openlibrary.org")){attempt.stop()}else{attempt.follow()}})).build()?)
}
fn provider_error(e:impl std::fmt::Display)->ApiError{ApiError(StatusCode::BAD_GATEWAY,e.to_string())}
async fn bounded_response(mut response:reqwest::Response,limit:usize)->Result<Vec<u8>>{
    response=response.error_for_status().map_err(provider_error)?;
    if response.content_length().is_some_and(|n|n>limit as u64){return Err(provider_error("Provider response exceeds size limit"));}
    let mut bytes=Vec::new();while let Some(chunk)=response.chunk().await.map_err(provider_error)?{if bytes.len()+chunk.len()>limit{return Err(provider_error("Provider response exceeds size limit"));}bytes.extend_from_slice(&chunk);}Ok(bytes)
}
#[derive(Deserialize)] struct CoverResults{docs:Vec<CoverResult>}
#[derive(Deserialize,Serialize)] struct CoverResult{cover_i:Option<u64>,title:Option<String>,author_name:Option<Vec<String>>}
async fn cover_search(State(app):State<App>,Path(id):Path<String>)->Result<Json<Value>>{
    let m:Metadata=task(app,move|_,c|{let raw:String=c.query_row("SELECT metadata FROM books WHERE id=?1",[id],|r|r.get(0)).optional()?.ok_or_else(missing)?;Ok(serde_json::from_str(&raw)?)}).await?;
    let title:String=m.title.chars().take(200).collect();let author:String=m.author.chars().take(200).collect();
    let response=cover_client()?.get("https://openlibrary.org/search.json").query(&[("title",title.as_str()),("author",author.as_str()),("fields","title,author_name,cover_i"),("limit","8")]).send().await.map_err(provider_error)?;
    let bytes=bounded_response(response,512*1024).await?;let results:CoverResults=serde_json::from_slice(&bytes).map_err(provider_error)?;
    let docs:Vec<_>=results.docs.into_iter().filter(|r|r.cover_i.is_some()).take(8).collect();Ok(Json(json!({"provider":"Open Library","items":docs})))
}
async fn fetch_cover(id:u64)->Result<Vec<u8>>{
    if id==0{return Err(invalid("Invalid cover identifier"));}
    let response=cover_client()?.get(format!("https://covers.openlibrary.org/b/id/{id}-M.jpg?default=false")).send().await.map_err(provider_error)?;
    let bytes=bounded_response(response,2*1024*1024).await?;
    if !bytes.starts_with(&[0xff,0xd8,0xff]){return Err(provider_error("Provider did not return a JPEG cover"));}Ok(bytes)
}
async fn cover_candidate(State(app):State<App>,Path((id,cover_id)):Path<(String,u64)>)->Result<Response>{
    task(app,move|_,c|{if c.query_row("SELECT 1 FROM catalog WHERE book_id=?1",[id],|r|r.get::<_,i64>(0)).optional()?.is_none(){return Err(missing());}Ok(())}).await?;
    let bytes=fetch_cover(cover_id).await?;Ok(([(header::CONTENT_TYPE,"image/jpeg")],Body::from(bytes)).into_response())
}
#[derive(Deserialize)] struct CoverChoice{cover_id:u64}
async fn cover_select(State(app):State<App>,Path(id):Path<String>,Json(choice):Json<CoverChoice>)->Result<Json<Value>>{
    let bytes=fetch_cover(choice.cover_id).await?;
    let permit=app.2.clone().acquire_owned().await.map_err(provider_error)?;
    task(app,move|_,c|{let _permit=permit;let thumb=books::thumbnail(&bytes).map_err(provider_error)?;
        let tx=c.unchecked_transaction()?;
        if tx.execute("UPDATE books SET cover_type='image/jpeg',cover=?1 WHERE id=?2",params![bytes,id])?==0{return Err(missing());}
        tx.execute("UPDATE catalog SET has_cover=1 WHERE book_id=?1",[&id])?;
        tx.execute("INSERT INTO thumbnails(book_id,data) VALUES(?1,?2) ON CONFLICT(book_id) DO UPDATE SET data=excluded.data",params![id,thumb])?;tx.commit()?;Ok(Json(json!({"ok":true})))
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
        tx.execute("INSERT INTO reading_state(book_id,status) VALUES(?1,'reading') ON CONFLICT(book_id) DO UPDATE SET status='reading',updated_at=CURRENT_TIMESTAMP",[&id])?;
        tx.commit()?;Ok(Json(Progress{page:p.page,revision:next}))
    }).await
}
#[derive(Deserialize)] struct Reading { status:String }
async fn set_reading(State(app):State<App>,Path(id):Path<String>,Json(r):Json<Reading>)->Result<Json<Value>>{
    if !matches!(r.status.as_str(),"reading"|"finished"|"unread"){return Err(invalid("Invalid reading status"));}
    task(app,move|_,c|{
        if !c.query_row("SELECT 1 FROM books WHERE id=?1",[&id],|r|r.get::<_,i64>(0)).optional()?.is_some(){return Err(missing());}
        c.execute("INSERT INTO reading_state(book_id,status) VALUES(?1,?2) ON CONFLICT(book_id) DO UPDATE SET status=excluded.status,updated_at=CURRENT_TIMESTAMP",params![id,r.status])?;
        Ok(Json(json!({"status":r.status})))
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
