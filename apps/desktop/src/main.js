import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import './style.css';

const api=(path,method='GET',body)=>invoke('api',{path:'/api/v1'+path,method,body:body??null});
const app=document.querySelector('#app');
const el=(tag,cls,text)=>{const n=document.createElement(tag);if(cls)n.className=cls;if(text!==undefined)n.textContent=text;return n;};
const button=(label,fn,cls='')=>{let b=el('button',cls,label); b.type='button';b.onclick=fn;return b;};
let prefs={};try{const value=JSON.parse(localStorage.getItem('readerPrefs')||'{}');if(value&&typeof value==='object'&&!Array.isArray(value))prefs=value;}catch{}
const state={query:'',letter:'',sort:'title',format:'',reading:false};
document.documentElement.dataset.theme=prefs.theme||'system';
const savePrefs=()=>{localStorage.setItem('readerPrefs',JSON.stringify(prefs));document.documentElement.dataset.theme=prefs.theme||'system';};
app.innerHTML='<aside class="sidebar"><div class="brand"><span class="brand-icon">▤</span><span>Моя библиотека</span></div><nav id="nav"></nav><div class="service" id="service">Проверка сервиса…</div></aside><main><header><div><h1 id="title">Мои книги</h1></div><div id="actions"></div></header><div id="notice" role="status"></div><section id="content"></section></main>';
const $=id=>document.getElementById(id);
const nav=$('nav'), content=$('content'), actions=$('actions');
nav.append(button('▤  Книги',()=>library(false),'nav-btn'),button('◷  Читаю',()=>library(true),'nav-btn'),button('＋  Импорт',()=>importBooks(),'nav-btn'),button('⚙  Настройки',()=>settings(),'nav-btn'));
function notice(text,error=false){$('notice').textContent=text;$('notice').className=error?'error':'';}
function fail(e){notice(e?.error||e?.message||String(e),true);}
let viewId=0, importTimer, cleanupView=()=>{};
function view(title){cleanupView();cleanupView=()=>{};viewId++;clearTimeout(importTimer);clearTimeout(searchTimer);app.classList.remove('reading-view','reader-fullscreen');$('title').textContent=title;actions.replaceChildren();content.replaceChildren();notice('');window.scrollTo(0,0);return viewId;}
async function health(){try{const x=await api('/health');$('service').textContent='● Сервис '+x.version;$('service').className='service online';}catch(e){$('service').textContent='○ Сервис недоступен';$('service').className='service';fail(e);}}
const thumbCache=new Map();let thumbActive=0;const thumbQueue=[];
function cacheThumb(id,src){thumbCache.delete(id);thumbCache.set(id,src);if(thumbCache.size>96)thumbCache.delete(thumbCache.keys().next().value);}
function pumpThumbs(){while(thumbActive<3&&thumbQueue.length){const item=thumbQueue.shift();if(!item.target.isConnected||!item.visible||item.loading||item.target.querySelector('img'))continue;item.loading=true;thumbActive++;api('/books/'+item.book.id+'/thumbnail').then(src=>{cacheThumb(item.book.id,src);if(item.visible&&item.target.isConnected)showThumb(item.target,src);}).catch(()=>{}).finally(()=>{item.loading=false;thumbActive--;pumpThumbs();});}}
function showThumb(target,src){if(target.querySelector('img'))return;const img=el('img');img.src=src;img.alt='Обложка';img.decoding='async';target.append(img);}
function cover(book,target,lazyObserver){target.classList.add('cover');target.append(el('span','cover-title',book.metadata.title),el('small','',book.metadata.author||'Автор неизвестен'));
 if(!book.has_cover)return;
 if(lazyObserver){target.coverItem={book,target,visible:false,loading:false};lazyObserver.observe(target);}
 else api('/books/'+book.id+'/cover').then(src=>{if(target.isConnected)showThumb(target,src);}).catch(()=>{});
}
let searchTimer;
async function library(reading=state.reading){
 if(state.reading!==reading){state.query='';state.letter='';}state.reading=reading;const activeView=view(reading?'Читаю':'Мои книги');
 const search=el('input','search');search.type='search';search.placeholder='Поиск по названию, автору, жанру, тегам';search.value=state.query;
 actions.append(button('＋ Импорт',()=>importBooks(),'primary'));
 const toolbar=el('div','toolbar');const sort=el('select');sort.setAttribute('aria-label','Сортировка');for(const [value,label] of [['title','По названию'],['recent','Недавно добавленные']]){const option=el('option','',label);option.value=value;sort.append(option);}sort.value=state.sort;sort.hidden=reading;sort.onchange=()=>{state.sort=sort.value;reset();};const formats=el('select');formats.setAttribute('aria-label','Формат книги');for(const [value,label] of [['','Все форматы'],['fb2','FB2'],['epub','EPUB']]){const option=el('option','',label);option.value=value;formats.append(option);}formats.value=state.format;formats.onchange=()=>{state.format=formats.value;reset();};toolbar.append(search,sort,formats,button('Обновить',()=>reset(),'secondary'));content.append(toolbar);
 const alphabet=el('div','alphabet');alphabet.setAttribute('aria-label','Фильтр по первой букве названия');const letters=['','А','Б','В','Г','Д','Е','Ё','Ж','З','И','Й','К','Л','М','Н','О','П','Р','С','Т','У','Ф','Х','Ц','Ч','Ш','Щ','Ъ','Ы','Ь','Э','Ю','Я',...'ABCDEFGHIJKLMNOPQRSTUVWXYZ','#'];
 for(const letter of letters){const b=button(letter||'Все',()=>{state.letter=letter;updateLetters();reset();},'letter');b.dataset.letter=letter;alphabet.append(b);}
 function updateLetters(){for(const b of alphabet.children)b.setAttribute('aria-pressed',String(b.dataset.letter===state.letter));}updateLetters();content.append(alphabet);
 const grid=el('div','book-grid'), sentinel=el('div','catalog-sentinel'), status=el('span','muted'), retry=button('Повторить загрузку',()=>load(),'secondary');retry.hidden=true;sentinel.append(status,retry);content.append(grid,sentinel);
 let sequence=0,offset=0,loading=false,done=false,failed=false;const seen=new Set();
 const coverObserver=new IntersectionObserver(entries=>{for(const entry of entries){const item=entry.target.coverItem;if(!item)continue;item.visible=entry.isIntersecting;if(item.visible){const cached=thumbCache.get(item.book.id);if(cached)showThumb(item.target,cached);else{if(!thumbQueue.includes(item))thumbQueue.push(item);pumpThumbs();}}else{item.target.querySelector('img')?.remove();}}},{rootMargin:'300px'});
 const scrollObserver=new IntersectionObserver(entries=>{if(entries.some(e=>e.isIntersecting)&&!failed)void load();},{rootMargin:'400px'});scrollObserver.observe(sentinel);
 cleanupView=()=>{coverObserver.disconnect();scrollObserver.disconnect();for(const item of thumbQueue)if(grid.contains(item.target))item.visible=false;};
 function reset(){sequence++;offset=0;loading=false;done=false;failed=false;seen.clear();for(const target of grid.querySelectorAll('.cover')){if(target.coverItem)target.coverItem.visible=false;coverObserver.unobserve(target);}grid.replaceChildren();retry.hidden=true;void load();}
 async function load(){
  if(loading||done||viewId!==activeView)return;const req=sequence;loading=true;failed=false;retry.hidden=true;status.textContent='Загрузка книг…';
  try{const query=new URLSearchParams({q:state.query,limit:'32',offset:String(offset),compact:'true',sort:state.sort,format:state.format,reading:String(reading)});if(state.letter)query.set('letter',state.letter);
    const rows=await api('/books?'+query);if(req!==sequence||viewId!==activeView)return;
    if(offset===0&&rows.length===0){grid.append(el('p','empty',reading?'Нет книг, которые вы сейчас читаете.':'Книги не найдены.'));}
    const fragment=document.createDocumentFragment();
    for(const book of rows){if(seen.has(book.id))continue;seen.add(book.id);const card=el('article','book-card');const thumb=el('div');cover(book,thumb,coverObserver);
      const openBtn=button('',()=>reader(book),'cover-button');openBtn.append(thumb);openBtn.setAttribute('aria-label','Читать '+book.metadata.title);
      card.append(openBtn,el('h3','',book.metadata.title),el('p','muted',book.metadata.author||'Автор неизвестен'));
      const row=el('div','card-actions');row.append(el('span','format',book.format.toUpperCase()),button('Подробнее',()=>detail(book),'text-btn'));card.append(row);if(book.reading_status==='reading')card.append(el('small','muted','Страница '+(book.page+1)));fragment.append(card);}
    grid.append(fragment);offset+=rows.length;done=rows.length<32;status.textContent=done?'Показано книг: '+seen.size:'Показано '+seen.size+' · прокрутите для загрузки';
  }catch(e){if(req===sequence&&viewId===activeView){fail(e);failed=true;retry.hidden=false;status.textContent='Не удалось загрузить книги';}}
  finally{if(req===sequence&&viewId===activeView){loading=false;if(!done&&!failed)requestAnimationFrame(()=>{if(sentinel.getBoundingClientRect().top<innerHeight+400)void load();});}}
 }
 search.oninput=()=>{state.query=search.value;clearTimeout(searchTimer);searchTimer=setTimeout(reset,250);};
 await load();
}
async function choose(directory){return open({directory,multiple:false,filters:directory?undefined:[{name:'Книги и архивы',extensions:['fb2','epub','zip']}]});}
async function importBooks(){const activeView=view('Импорт книг');actions.append(button('← Библиотека',()=>library(),'secondary'));
 const form=el('div','panel');form.append(el('h2','','Источник книг'),el('p','muted','Выберите папку или файл. Оригиналы останутся на месте.'));
 const path=el('input');path.placeholder='C:\\Книги';const row=el('div','row');row.append(path,button('Папка',async()=>{try{path.value=await choose(true)||path.value;}catch(e){fail(e);}}),button('Файл',async()=>{try{path.value=await choose(false)||path.value;}catch(e){fail(e);}}));
 const start=button('Добавить в очередь',async()=>{if(!path.value.trim()){notice('Укажите путь к файлу или папке.',true);return;}start.disabled=true;try{await api('/imports','POST',{path:path.value.trim()});if(viewId===activeView){notice('Задание добавлено. Можно вернуться к книгам — импорт продолжится.');path.value='';await refresh();}}catch(e){if(viewId===activeView)fail(e);}finally{start.disabled=false;}},'primary');
 form.append(row,start);content.append(form);
 const history=el('section','panel');history.append(el('h2','','Задания импорта'));const jobs=el('div','import-jobs');history.append(jobs);content.append(history);
 const statuses={queued:'В очереди',running:'Выполняется',completed:'Завершено',failed:'Ошибка',cancelled:'Отменено'};
 let refreshing=false;
 const opened=new Set();
 async function refresh(){
  clearTimeout(importTimer);if(viewId!==activeView||refreshing)return;refreshing=true;
  try{const list=await api('/imports');if(viewId!==activeView)return;
   jobs.replaceChildren();if(!list.length)jobs.append(el('p','muted','Заданий пока нет.'));
   for(const job of list){const item=el('article','import-job'),top=el('div','import-job-header');const busy=['queued','running'].includes(job.status);
    top.append(el('strong','import-path',job.path),el('span','job-status '+(job.status==='failed'?'error':''),job.cancel_requested&&job.status==='running'?'Отмена…':statuses[job.status]||job.status));
    item.append(top);if(job.status==='running'){const progress=el('progress','job-progress');progress.removeAttribute('value');progress.setAttribute('aria-label','Импорт выполняется');item.append(progress);}
    item.append(el('p','muted',`Файлов: ${job.processed_files} · Добавлено: ${job.imported} · Восстановлено: ${job.recovered||0} · Дубликаты: ${job.duplicates} · Ошибки: ${job.failed}`));
    if(job.current_file)item.append(el('p','muted import-path',job.current_file));if(job.error)item.append(el('p','error',job.error));
    if(job.errors?.length){const details=el('details');details.open=opened.has(job.id);details.ontoggle=()=>{if(details.open)opened.add(job.id);else opened.delete(job.id);};details.append(el('summary','','Подробности ошибок'),el('pre','',job.errors.join('\n')));item.append(details);}
    if(job.warnings?.length){const details=el('details');details.append(el('summary','','Восстановленные книги — проверьте текст'),el('pre','',job.warnings.join('\n')));item.append(details);}
    if(busy){const cancel=button('Отменить',async()=>{cancel.disabled=true;try{await api('/imports/'+job.id+'/cancel','POST');await refresh();}catch(e){if(viewId===activeView)fail(e);cancel.disabled=false;}},'secondary');cancel.disabled=job.cancel_requested;item.append(cancel);}
    jobs.append(item);
   }
  }catch(e){if(viewId===activeView)fail(e);}finally{refreshing=false;if(viewId===activeView)importTimer=setTimeout(refresh,1200);}
 }
 await refresh();
}
async function detail(book){const activeView=view('О книге');actions.append(button('← Библиотека',()=>library(),'secondary'),button('Читать',()=>reader(book),'primary'));
 try{book=await api('/books/'+book.id);if(viewId!==activeView)return;}catch(e){if(viewId===activeView)fail(e);return;}
 const panel=el('div','details panel'), thumb=el('div');cover(book,thumb);
 const fields=el('form','fields');const m={...book.metadata}; const labels={title:'Название',author:'Автор',series:'Серия',genre:'Жанр',year:'Год',tags:'Теги через запятую',rating:'Оценка (0–5)',description:'Описание',comments:'Комментарии'};
 for(const [key,label] of Object.entries(labels)){const l=el('label','field',label);const i=el(['description','comments'].includes(key)?'textarea':'input');i.name=key;i.value=Array.isArray(m[key])?m[key].join(', '):m[key]??'';if(key==='rating'){i.type='number';i.min=0;i.max=5;}l.append(i);fields.append(l);}
 let save=el('button','primary','Сохранить');save.type='submit';fields.append(save);
 fields.onsubmit=async e=>{e.preventDefault();let v=Object.fromEntries(new FormData(fields));v.rating=Number(v.rating);v.tags=v.tags.split(',').map(s=>s.trim()).filter(Boolean);try{await api('/books/'+book.id,'PUT',v);book.metadata=v;notice('Изменения сохранены');}catch(e){fail(e);}};
 const coverColumn=el('div','cover-column');coverColumn.append(thumb);const lookup=button('Найти обложку',async()=>{if(!confirm('Отправить название и автора этой книги в каталог Open Library для поиска обложки?'))return;lookup.disabled=true;try{const results=await api('/books/'+book.id+'/cover-search','POST');if(viewId!==activeView)return;const choices=el('div','cover-choices');if(!results.items.length)choices.append(el('p','muted','Обложки не найдены.'));for(const item of results.items){const row=el('div','cover-choice');row.append(el('strong','',item.title||'Без названия'),el('p','muted',(item.author_name||[]).join(', ')));const preview=button('Предпросмотр',async()=>{preview.disabled=true;try{const src=await api('/books/'+book.id+'/cover-candidate/'+item.cover_i);if(viewId!==activeView)return;const img=el('img');img.src=src;img.alt='Вариант обложки';row.append(img);row.append(button('Применить',async()=>{try{await api('/books/'+book.id+'/cover-select','PUT',{cover_id:item.cover_i});thumbCache.delete(book.id);if(viewId===activeView)detail({...book,has_cover:true});}catch(e){fail(e);}},'primary'));}catch(e){fail(e);preview.disabled=false;}},'secondary');row.append(preview);choices.append(row);}coverColumn.querySelector('.cover-choices')?.remove();coverColumn.append(choices);}catch(e){if(viewId===activeView)fail(e);}finally{lookup.disabled=false;}},'secondary');coverColumn.append(lookup);
 panel.append(coverColumn,fields);content.append(panel);
}
function select(label,values,current,fn){const l=el('label','field',label);const s=el('select');for(const [value,text] of values){let o=el('option','',text);o.value=value;s.append(o);}s.value=current;s.onchange=()=>fn(s.value);l.append(s);return l;}
function appearance(panel,refresh){
 panel.append(select('Тема',[['system','Системная'],['light','Светлая'],['dark','Тёмная'],['sepia','Сепия']],prefs.theme||'system',v=>{prefs.theme=v;savePrefs();refresh?.();}));
 panel.append(select('Шрифт',[['serif','Книжный'],['sans-serif','Без засечек'],['monospace','Моноширинный']],prefs.font||'serif',v=>{prefs.font=v;savePrefs();refresh?.();}));
 panel.append(select('Размер текста',[['1','Обычный'],['1.2','Крупный'],['1.4','Очень крупный'],['0.9','Мелкий']],prefs.size||'1',v=>{prefs.size=v;savePrefs();refresh?.();}));
 panel.append(select('Отступы',[['compact','Компактные'],['normal','Обычные'],['wide','Широкие']],prefs.margin||'normal',v=>{prefs.margin=v;savePrefs();refresh?.();}));
 panel.append(select('Выравнивание',[['left','По левому краю'],['justify','По ширине']],prefs.align||'justify',v=>{prefs.align=v;savePrefs();refresh?.();}));
 panel.append(select('Межстрочный интервал',[['compact','Компактный'],['normal','Обычный'],['wide','Свободный']],prefs.spacing||'normal',v=>{prefs.spacing=v;savePrefs();refresh?.();}));
}
async function settings(){view('Настройки');const panel=el('div','panel');panel.append(el('h2','','Хранилище'));content.append(panel);
 try{const s=await api('/settings');const input=el('input');input.value=s.library;const row=el('div','row');row.append(input,button('Выбрать',async()=>{try{input.value=await choose(true)||input.value;}catch(e){fail(e);}}));panel.append(el('label','field','Папка библиотеки'),row,button('Сохранить путь',async()=>{try{await api('/settings','PUT',{library:input.value});notice('Путь сохранён');}catch(e){fail(e);}},'primary'),el('p','muted','API: '+s.listen+' · Локальный доступ'));}
 catch(e){fail(e);}
 const theme=el('div','panel');theme.append(el('h2','','Оформление читалки'));appearance(theme);content.append(theme);
 const future=el('div','panel');future.append(el('h2','','Интеллектуальные функции'),el('p','muted','Локальный ИИ пока не подключён. Поиск обложек через Open Library запускается вручную из карточки книги.'));content.append(future);
}
async function reader(book){const activeView=view(book.metadata.title);app.classList.add('reading-view');let fullscreen=false;
 const full=button('⛶ На весь экран',()=>toggleFull(),'secondary');const finish=button('✓ Прочитано',async()=>{try{await api('/books/'+book.id+'/reading','PUT',{status:'finished'});if(viewId===activeView)library(true);}catch(e){fail(e);}},'secondary');
 actions.append(button('← Библиотека',()=>library(),'secondary'),full,finish);
 async function toggleFull(force){const next=force??!fullscreen;try{await invoke('reader_fullscreen',{enabled:next});if(viewId!==activeView){if(next)await invoke('reader_fullscreen',{enabled:false});return;}fullscreen=next;app.classList.toggle('reader-fullscreen',next);full.textContent=next?'⛶ Выйти из полного экрана':'⛶ На весь экран';}catch(e){fail(e);}}
 const controls=el('details','reader-settings');controls.append(el('summary','','Внешний вид'));
 const bookView=el('div','reader-book'),text=el('div','reader-page'),footer=el('div','reader-bottom');bookView.append(text);bookView.tabIndex=0;bookView.setAttribute('aria-label','Страница книги');
 const refresh=()=>{bookView.dataset.font=prefs.font||'serif';bookView.dataset.size=prefs.size||'1';bookView.dataset.margin=prefs.margin||'normal';bookView.dataset.align=prefs.align||'justify';bookView.dataset.spacing=prefs.spacing||'normal';};refresh();appearance(controls,refresh);
 const toc=el('select','chapter-select');toc.setAttribute('aria-label','Оглавление');toc.disabled=true;
 const tocLabel=el('label','field chapter-field','Оглавление');tocLabel.append(toc);
 const progressBar=el('progress','reading-progress');progressBar.max=1;progressBar.value=0;progressBar.setAttribute('aria-label','Прогресс чтения');
 const readerToolbar=el('div','reader-toolbar');readerToolbar.append(controls,tocLabel);const stage=el('div','reader-stage');const leftZone=button('‹',()=>turn(-1),'page-zone page-zone-left'),rightZone=button('›',()=>turn(1),'page-zone page-zone-right');leftZone.setAttribute('aria-label','Предыдущая страница');rightZone.setAttribute('aria-label','Следующая страница');stage.append(leftZone,bookView,rightZone);content.append(readerToolbar,stage,progressBar,footer);
 let progress, index=0,total=1,busy=false,chapterItems=[];
 const prev=button('← Назад',()=>turn(-1),'secondary'), next=button('Вперёд →',()=>turn(1),'primary'), counter=el('span','');
 const jump=el('input','page-input');jump.type='number';jump.min=1;jump.value=1;jump.setAttribute('aria-label','Номер страницы');const jumpForm=el('form','page-jump');const jumpButton=el('button','secondary','Перейти');jumpButton.type='submit';jumpForm.append(jump,counter,jumpButton);
 footer.append(prev,jumpForm,next);prev.disabled=true;next.disabled=true;jump.disabled=true;jumpButton.disabled=true;
 function syncChapter(selected){let current=0;for(let i=0;i<chapterItems.length;i++)if(chapterItems[i].page<index||chapterItems[i].page===index&&chapterItems[i].offset===0)current=i;toc.value=String(selected??current);}
 function renderPage(data,selected){
  const source=data.text||'', events=[], images=[];let target;
  chapterItems.forEach((chapter,i)=>{if(chapter.page===data.index)events.push({offset:chapter.offset??0,chapter:i});});
  for(const image of data.illustrations||[])events.push({offset:image.offset,image});
  events.sort((a,b)=>a.offset-b.offset);text.replaceChildren();let pos=0;
  for(const event of events){const offset=Math.max(pos,Math.min(source.length,event.offset));text.append(document.createTextNode(source.slice(pos,offset)));pos=offset;
   if(event.image){const figure=el('figure','reader-illustration'),img=el('img');img.alt=event.image.alt||'Иллюстрация';figure.append(img);if(event.image.alt)figure.append(el('figcaption','',event.image.alt));text.append(figure);images.push({img,figure,id:event.image.id});}
   else{const anchor=el('span','chapter-anchor');text.append(anchor);if(event.chapter===selected)target=anchor;}
  }
  text.append(document.createTextNode(source.slice(pos)));if(!source&&!images.length)text.textContent='Текст не извлечён из файла.';
  void (async()=>{for(const image of images){if(viewId!==activeView||!text.contains(image.figure))return;try{const src=await api('/books/'+book.id+'/illustrations/'+image.id);if(text.contains(image.figure))image.img.src=src;}catch{if(text.contains(image.figure))image.figure.append(el('small','muted','Иллюстрация недоступна.'));}}})();
  return target;
 }
 async function show(i,save,selected,fromEnd=false){
  if(busy||(!progress&&save))return;busy=true;prev.disabled=true;next.disabled=true;jump.disabled=true;jumpButton.disabled=true;toc.disabled=true;
  try{const data=await api('/books/'+book.id+'/page?index='+i);
    if(save){progress=await api('/books/'+book.id+'/progress','PUT',{page:i,revision:progress.revision});}
    if(viewId!==activeView)return;index=i;total=data.total;const target=renderPage(data,selected);counter.textContent='/ '+total;jump.max=total;jump.value=index+1;progressBar.value=(index+1)/total;syncChapter(selected);bookView.scrollTop=fromEnd?bookView.scrollHeight:0;if(target)bookView.scrollTop=Math.max(0,target.getBoundingClientRect().top-bookView.getBoundingClientRect().top+bookView.scrollTop);if(save&&!matchMedia('(prefers-reduced-motion: reduce)').matches)text.animate([{opacity:.35,transform:`translateX(${fromEnd?'-':'+'}0.6rem)`},{opacity:1,transform:'translateX(0)'}],{duration:180,easing:'ease-out'});
  }catch(e){if(viewId===activeView)fail(e);if(e?.status===409){try{progress=await api('/books/'+book.id+'/progress');if(viewId===activeView)notice('Прогресс изменён другим клиентом. Откройте книгу заново.',true);progress=null;}catch(err){if(viewId===activeView)fail(err);}}}
  finally{busy=false;prev.disabled=!progress;next.disabled=!progress;leftZone.disabled=!progress;rightZone.disabled=!progress;jump.disabled=!progress;jumpButton.disabled=!progress;toc.disabled=!progress||chapterItems.length<2;}
 }
 const turn=delta=>{if(busy||!progress)return;const max=bookView.scrollHeight-bookView.clientHeight;if(delta>0&&bookView.scrollTop<max-2){bookView.scrollBy({top:bookView.clientHeight*.9,behavior:'smooth'});return;}if(delta<0&&bookView.scrollTop>2){bookView.scrollBy({top:-bookView.clientHeight*.9,behavior:'smooth'});return;}const i=index+delta;if(i>=0&&i<total)show(i,true,undefined,delta<0);};
 jumpForm.onsubmit=e=>{e.preventDefault();const page=Number(jump.value)-1;if(Number.isInteger(page)&&page>=0&&page<total)show(page,true);};
 toc.onchange=()=>{const selected=Number(toc.value),chapter=chapterItems[selected];if(chapter)show(chapter.page,true,selected);};
 const keyboard=e=>{if(viewId!==activeView)return;if(e.key==='Escape'&&fullscreen){e.preventDefault();void toggleFull(false);}else if(e.key==='F11'){e.preventDefault();void toggleFull();}else if(e.target.closest?.('input,select,textarea,button,summary'))return;else if(['ArrowLeft','PageUp'].includes(e.key)){e.preventDefault();turn(-1);}else if(['ArrowRight','PageDown',' '].includes(e.key)){e.preventDefault();turn(1);}};document.addEventListener('keydown',keyboard);
 let touchStart=null;bookView.addEventListener('touchstart',e=>{const t=e.changedTouches[0];if(t)touchStart={x:t.clientX,y:t.clientY};},{passive:true});bookView.addEventListener('touchend',e=>{const t=e.changedTouches[0];if(t&&touchStart){const dx=t.clientX-touchStart.x,dy=t.clientY-touchStart.y;if(Math.abs(dx)>65&&Math.abs(dx)>Math.abs(dy)*1.5)turn(dx<0?1:-1);}touchStart=null;},{passive:true});
 cleanupView=()=>{document.removeEventListener('keydown',keyboard);if(fullscreen)void invoke('reader_fullscreen',{enabled:false}).catch(()=>{});};
 try{const [saved,chapters]=await Promise.all([api('/books/'+book.id+'/progress'),api('/books/'+book.id+'/chapters')]);if(viewId!==activeView)return;progress=saved;chapterItems=chapters.items;for(let i=0;i<chapterItems.length;i++){const o=el('option','',chapterItems[i].title);o.value=String(i);toc.append(o);}if(!chapters.indexed)tocLabel.append(el('small','muted','Книга импортирована до появления оглавления.'));await api('/books/'+book.id+'/reading','PUT',{status:'reading'});await show(progress.page,false);bookView.focus({preventScroll:true});}catch(e){if(viewId===activeView)fail(e);}
}
health();library();
