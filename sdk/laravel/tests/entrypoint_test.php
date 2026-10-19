<?php
declare(strict_types=1);
$autoload=getenv('PLIEGO_TEST_FRAMEWORK_AUTOLOAD');
if(!is_string($autoload)||!is_file($autoload)){throw new RuntimeException('Existing real framework autoload required');}
$loader=require $autoload;
$sdk=dirname(__DIR__,2);
$source=is_file($sdk.'/php/tests/fake_api2.php')?dirname($sdk):dirname($sdk,3).'/pliego-fixture-security-001';
foreach(['Pliego\\Php\\'=>'php','Pliego\\Laravel\\'=>'laravel'] as $prefix=>$package){$loader->setPsr4($prefix,[$sdk.'/'.$package.'/src',$source.'/sdk/'.$package.'/src']);}
$loader->register(true);
use Illuminate\Container\Container;
use Illuminate\Events\Dispatcher;
use Illuminate\Filesystem\Filesystem;
use Illuminate\View\Compilers\BladeCompiler;
use Illuminate\View\Engines\CompilerEngine;
use Illuminate\View\Engines\EngineResolver;
use Illuminate\View\Factory;
use Illuminate\View\FileViewFinder;
use Pliego\Laravel\DocumentFactory;
use Pliego\Php\DocumentEngine;
use Pliego\Php\RenderOptions;
$checks=0;
function pathExpect(bool $ok,string $why):void{global $checks;if(!$ok){throw new RuntimeException($why);}++$checks;}
$root=sys_get_temp_dir().DIRECTORY_SEPARATOR.'pliego-laravel-entrypoint-'.bin2hex(random_bytes(5));mkdir($root.'/views',0700,true);mkdir($root.'/cache',0700);
file_put_contents($root.'/views/invoice.blade.php','<p>Invoice {{ $number }}</p>');
$files=new Filesystem;$container=new Container;$resolver=new EngineResolver;
$resolver->register('blade',fn()=>new CompilerEngine(new BladeCompiler($files,$root.'/cache'),$files));
$views=new Factory($resolver,new FileViewFinder($files,[$root.'/views']),new Dispatcher($container));$views->setContainer($container);
$engine=new DocumentEngine([PHP_BINARY,$source.'/sdk/php/tests/fake_api2.php'],$root.DIRECTORY_SEPARATOR.'jobs');
$defaults=new RenderOptions(entrypoint:'templates/default.html');$factory=new DocumentFactory($views,$engine,$defaults);
$pending=$factory->view('invoice',['number'=>'<42>']);
pathExpect($pending->entrypoint('long-statement/document.html')===$pending,'setter not fluent');
$result=$pending->render();pathExpect($result->metadata['request']['input']['entrypoint']==='long-statement/document.html','fluent entrypoint not propagated');
pathExpect(file_get_contents($result->inputPath.'/long-statement/document.html')==='<p>Invoice &lt;42&gt;</p>','Blade HTML altered while staging');
$next=$factory->view('invoice',['number'=>43])->render();pathExpect($next->metadata['request']['input']['entrypoint']==='templates/default.html','entrypoint override leaked');
pathExpect($defaults->entrypoint==='templates/default.html','immutable defaults mutated');
try{$pending->entrypoint('../unsafe.html');throw new RuntimeException('unsafe fluent path accepted');}catch(InvalidArgumentException){++$checks;}
echo "PASS $checks Laravel entrypoint checks; real Blade, fake API2; no native rendering\n";
