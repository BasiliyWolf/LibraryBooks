import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import './style.css';

const api=(path,method='GET',body)=>invoke('api',{path:'/api/v1'+path,method,body:body??null});
const app=document.querySelector('#app');
const el=(tag,cls,text)=>{const n=document.createElement(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;return n;};
const button=(label,fn,cls='')=>{let b=el('button',cls,label); b.type='button';b.onclick=fn;return b;};
const prefs=JSON.parse(localStorage.getItem('readerPrefs')||'{}');
const state={books:[],query:'',offset:0,book:null,reader:null,busy:false};
document.documentElement.dataset.theme=prefs.theme||'system';
const savePrefs=()=>{localStorage.setItem('readerPrefs',JSON.stringify(prefs));document.documentElement.dataset.theme=prefs.theme||'system';};
app.innerHTML='<aside class="sidebar"><div class="brand"><span class="brand-icon">▤</span><span>Моя библиотека</span></div><nav id="nav"></nav><div class="service" id="service">Проверка сервиса…</div></aside><main><header><div><h1 id="title">Мои книги</h1></div><div id="actions"></div></header><div id="notice" role="status"></div><section id="content"></section></main>';
const $=id=>document.getElementById(id);
const nav=$('nav'), content=$('content'), actions=$('actions');
nav.append(button('▤  Книги',()=>library(),'nav-btn'),button('⚙  Настройки',()=>settings(),'nav-btn'));
function notice(text,error=false){$('notice').textContent=text;$('notice').className=error?'error':'';}
function fail(e){notice(e?.error||e?.message||String(e),true);}
function view(title){$('title').textContent=title;actions.replaceChildren();content.replaceChildren();notice('');}
async function health(){try{const x=await api('/health');$('service').textContent='● Сервис '+x.version;$('service').className='service online';}catch(e){$('service').textContent='○ Сервис недоступен';$('service').className='service';fail(e);}}
function cover(book,target){target.classList.add('cover');if(book.has_cover){api('/books/'+book.id+'/cover').then(src=>{const img=el('img');img.src=src;img.alt='Обложка';target.replaceChildren(img);}).catch(()=>{});}
 target.append(el('span','cover-title',book.metadata.title),el('small','',book.metadata.author||'Автор неизвестен'));}
let searchTimer;
async function library(reset=true){
 if(reset){state.offset=0;view('Мои книги');}
 if(!reset)return;
 const search=el('input','search');search.type='search';search.placeholder='Поиск по названию, автору, жанру, тегам';search.value=state.query;
 actions.append(button('＋ Импорт',()=>importBooks(),'primary'));
 const toolbar=el('div','toolbar'); toolbar.append(search,button('Обновить',()=>load(true),'secondary'));content.append(toolbar);
 const grid=el('div','book-grid'), more=button('Загрузить ещё',()=>load(false),'secondary');content.append(grid,more);
 let sequence=0;
 async function load(clear){
  const req=++sequence;if(clear){state.offset=0;grid.replaceChildren();}
  try{const rows=await api('/books?q='+encodeURIComponent(state.query)+'&limit=48&offset='+state.offset);if(req!==sequence)return;
    if(clear&&rows.length===0){grid.append(el('p','empty','В библиотеке пока нет подходящих книг. Импортируйте FB2, EPUB или ZIP.'));}
    for(const book of rows){const card=el('article','book-card');const thumb=el('div');cover(book,thumb);
      const openBtn=button('',()=>reader(book),'cover-button');openBtn.append(thumb);openBtn.setAttribute('aria-label','Читать '+book.metadata.title);
      card.append(openBtn,el('h3','',book.metadata.title),el('p','muted',book.metadata.author||'Автор неизвестен'));
      const row=el('div','card-actions');row.append(el('span','format',book.format.toUpperCase()),button('Подробнее',()=>detail(book),'text-btn'));card.append(row);grid.append(card);}
    state.offset+=rows.length;more.hidden=rows.length<48;
  }catch(e){fail(e);more.hidden=true;}
 }
 search.oninput=()=>{state.query=search.value;clearTimeout(searchTimer);searchTimer=setTimeout(()=>load(true),250);};
 await load(true);
}
async function choose(directory){return open({directory,multiple:false,filters:directory?undefined:[{name:'Книги и архивы',extensions:['fb2','epub','zip']}]});}
async function importBooks(){view('Импорт книг');actions.append(button('← Библиотека',()=>library(),'secondary'));
 const form=el('div','panel');form.append(el('h2','','Источник книг'),el('p','muted','Выберите папку или файл. Оригиналы останутся на месте.'));
 const path=el('input');path.placeholder='C:\\Книги';const row=el('div','row');row.append(path,button('Папка',async()=>{try{path.value=await choose(true)||path.value;}catch(e){fail(e);}}),button('Файл',async()=>{try{path.value=await choose(false)||path.value;}catch(e){fail(e);}}));
 const start=button('Начать импорт',async()=>{if(!path.value.trim())return;start.disabled=true;notice('Импорт выполняется…');try{let r=await api('/import','POST',{path:path.value});notice('Добавлено: '+r.imported+' · Дубликаты: '+r.duplicates+' · Ошибки: '+r.failed);if(r.errors.length){const pre=el('pre','',r.errors.join('\n'));form.append(pre);}}catch(e){fail(e);}finally{start.disabled=false;}},'primary');form.append(row,start);content.append(form);
}
async function detail(book){view('О книге');actions.append(button('← Библиотека',()=>library(),'secondary'),button('Читать',()=>reader(book),'primary'));
 const panel=el('div','details panel'), thumb=el('div');cover(book,thumb);
 const fields=el('form','fields');const m={...book.metadata}; const labels={title:'Название',author:'Автор',series:'Серия',genre:'Жанр',year:'Год',tags:'Теги через запятую',rating:'Оценка (0–5)',description:'Описание',comments:'Комментарии'};
 for(const [key,label] of Object.entries(labels)){const l=el('label','field',label);const i=el(['description','comments'].includes(key)?'textarea':'input');i.name=key;i.value=Array.isArray(m[key])?m[key].join(', '):m[key]??'';if(key==='rating'){i.type='number';i.min=0;i.max=5;}l.append(i);fields.append(l);}
 let save=el('button','primary','Сохранить');save.type='submit';fields.append(save);
 fields.onsubmit=async e=>{e.preventDefault();let v=Object.fromEntries(new FormData(fields));v.rating=Number(v.rating);v.tags=v.tags.split(',').map(s=>s.trim()).filter(Boolean);try{await api('/books/'+book.id,'PUT',v);book.metadata=v;notice('Изменения сохранены');}catch(e){fail(e);}};
 panel.append(thumb,fields);content.append(panel);
}
function select(label,values,current,fn){const l=el('label','field',label);const s=el('select');for(const [value,text] of values){let o=el('option','',text);o.value=value;s.append(o);}s.value=current;s.onchange=()=>fn(s.value);l.append(s);return l;}
function appearance(panel,refresh){
 panel.append(select('Тема',[['system','Системная'],['light','Светлая'],['dark','Тёмная'],['sepia','Сепия']],prefs.theme||'system',v=>{prefs.theme=v;savePrefs();refresh?.();}));
 panel.append(select('Шрифт',[['serif','Книжный'],['sans-serif','Без засечек'],['monospace','Моноширинный']],prefs.font||'serif',v=>{prefs.font=v;savePrefs();refresh?.();}));
 panel.append(select('Размер текста',[['1','Обычный'],['1.2','Крупный'],['1.4','Очень крупный'],['0.9','Мелкий']],prefs.size||'1',v=>{prefs.size=v;savePrefs();refresh?.();}));
 panel.append(select('Отступы',[['compact','Компактные'],['normal','Обычные'],['wide','Широкие']],prefs.margin||'normal',v=>{prefs.margin=v;savePrefs();refresh?.();}));
 panel.append(select('Выравнивание',[['left','По левому краю'],['justify','По ширине']],prefs.align||'justify',v=>{prefs.align=v;savePrefs();refresh?.();}));
}
async function settings(){view('Настройки');const panel=el('div','panel');panel.append(el('h2','','Хранилище'));content.append(panel);
 try{const s=await api('/settings');const input=el('input');input.value=s.library;const row=el('div','row');row.append(input,button('Выбрать',async()=>{try{input.value=await choose(true)||input.value;}catch(e){fail(e);}}));panel.append(el('label','field','Папка библиотеки'),row,button('Сохранить путь',async()=>{try{await api('/settings','PUT',{library:input.value});notice('Путь сохранён');}catch(e){fail(e);}},'primary'),el('p','muted','API: '+s.listen+' · Локальный доступ'));}
 catch(e){fail(e);}
 const theme=el('div','panel');theme.append(el('h2','','Оформление читалки'));appearance(theme);content.append(theme);
 const future=el('div','panel');future.append(el('h2','','Интеллектуальные функции'),el('p','muted','Локальный ИИ и онлайн-поиск обложек пока не подключены.'));content.append(future);
}
async function reader(book){view(book.metadata.title);actions.append(button('← Библиотека',()=>library(),'secondary'));
 const controls=el('details','reader-settings');controls.append(el('summary','','Внешний вид'));
 const bookView=el('div','reader-book'),text=el('div','reader-page'),footer=el('div','reader-bottom');bookView.append(text);
 const refresh=()=>{bookView.dataset.font=prefs.font||'serif';bookView.dataset.size=prefs.size||'1';bookView.dataset.margin=prefs.margin||'normal';bookView.dataset.align=prefs.align||'justify';};refresh();appearance(controls,refresh);
 content.append(controls,bookView,footer);
 let progress, index=0,total=1,busy=false;
 const prev=button('← Назад',()=>turn(-1),'secondary'), next=button('Вперёд →',()=>turn(1),'primary'), counter=el('span','');
 footer.append(prev,counter,next);
 async function show(i,save){
  if(busy)return;busy=true;prev.disabled=true;next.disabled=true;
  try{const data=await api('/books/'+book.id+'/page?index='+i);
    if(save){progress=await api('/books/'+book.id+'/progress','PUT',{page:i,revision:progress.revision});}
    index=i;total=data.total;text.textContent=data.text||'Текст не извлечён из файла.';text.scrollTop=0;counter.textContent=(index+1)+' / '+total;
  }catch(e){fail(e);if(e?.status===409){progress=await api('/books/'+book.id+'/progress');notice('Прогресс обновлён другим клиентом. Откройте книгу заново.',true);}}
  finally{busy=false;prev.disabled=index===0;next.disabled=index>=total-1;}
 }
 const turn=delta=>{const i=index+delta;if(i>=0&&i<total)show(i,true);};
 try{progress=await api('/books/'+book.id+'/progress');await show(progress.page,false);}catch(e){fail(e);}
 bookView.addEventListener('keydown',e=>{if(e.key==='ArrowLeft')turn(-1);if(e.key==='ArrowRight')turn(1);});bookView.tabIndex=0;
}
health();library();
